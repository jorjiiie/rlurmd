use super::{
    Config,
    job::{Execution, Job, JobState, Phase, PreparedJob, Scheduled},
    job_config::prepare_job,
    scheduler::{self, Resources},
    storage::Storage,
};
use crate::model::{self, JobInfo, JobRef, Outcome, StagedJob};
use anyhow::{Context, Result, ensure};
use std::path::PathBuf;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub struct Queue {
    session_ms: u64,
    capacity: Resources,
    storage: Storage,
    history: super::history::History,
    jobs: Vec<Job>,
}
impl Queue {
    pub fn new(root: PathBuf, config: Config) -> Result<Self> {
        ensure!(
            config.memory > 0 && config.cores > 0,
            "memory and cores must be positive"
        );
        let storage = Storage::new(root)?;
        let history = storage.load_history();
        Ok(Self {
            session_ms: now_ms(),
            capacity: Resources {
                cpus: config.cores,
                mem_gb: config.memory,
                gpus: config.gpus,
            },
            storage,
            history,
            jobs: Vec::new(),
        })
    }

    fn transition<T>(&mut self, id: u64, change: impl FnOnce(&mut Job) -> Result<T>) -> Result<T> {
        let index = self
            .jobs
            .iter()
            .position(|j| j.id == id)
            .context("job not found")?;
        let job = &mut self.jobs[index];
        let reserved_slots = job.reservation().map(|(_, slots)| slots.to_vec());
        let result = change(job)?;
        match job.submitted() {
            Some((_, Phase::Running(_) | Phase::Held(..))) => {
                job.timing.started_ms.get_or_insert_with(now_ms);
            }
            Some((_, Phase::Cancelled | Phase::Finished(_) | Phase::Quarantined(..))) => {
                job.timing.finished_ms.get_or_insert_with(now_ms);
            }
            _ => {}
        }
        let mut view = job.view();
        if let Some(slots) = reserved_slots {
            view.gpu_slots = slots;
        }
        self.storage.record_status(&view);
        if view.timing.finished_ms.is_some() && !view.quarantined {
            self.jobs.remove(index);
            self.history.complete(view);
        }
        Ok(result)
    }

    pub fn resolve(&self, reference: &JobRef) -> Result<u64> {
        let name = match reference {
            JobRef::Id(id) => return Ok(*id),
            JobRef::Name(name) => name,
        };
        let mut matches = self.jobs.iter().filter(|job| {
            matches!(job.submitted(), Some((spec, Phase::Queued | Phase::Running(_))) if matches!(spec.execution, Execution::Python(_)) && spec.name == *name)
        });
        let job = matches.next().context("no active job with that name")?;
        ensure!(matches.next().is_none(), "ambiguous name, use ID");
        Ok(job.id)
    }

    pub fn info(&self, id: u64) -> Result<JobInfo> {
        self.jobs
            .iter()
            .find(|job| job.id == id)
            .map(Job::to_info)
            .or_else(|| {
                self.history
                    .iter()
                    .find(|j| j.info.id == id)
                    .map(|j| j.info.clone())
            })
            .context("job not found")
    }
    pub fn priority(&mut self, id: u64, value: i32) -> Result<()> {
        self.transition(id, |job| job.reprioritize(value))
    }
    pub fn list(&self) -> Vec<JobInfo> {
        self.jobs
            .iter()
            .map(Job::to_info)
            .chain(self.history.iter().map(|v| v.info.clone()))
            .collect()
    }

    // Snapshot only in-memory scheduler state. Never read logs or job files
    // on behalf of a dashboard client.
    pub fn status(&self) -> model::Status {
        self.snapshot(None)
    }

    pub fn snapshot(&self, known_history: Option<u64>) -> model::Status {
        let free = self
            .jobs
            .iter()
            .filter_map(Job::reservation)
            .fold(self.capacity, |free, (resources, _)| {
                free.remaining(resources)
            });
        let mut jobs: Vec<_> = self.jobs.iter().map(Job::view).collect();
        let active_count = jobs.len();
        if known_history != Some(self.history.revision) {
            jobs.extend(self.history.iter().cloned());
        }
        model::Status {
            history_revision: self.history.revision,
            active_count,
            host: None,
            jobs_dir: Some(self.storage.jobs_dir()),
            now_ms: now_ms(),
            session_ms: self.session_ms,
            capacity: self.capacity,
            reserved: self.capacity.remaining(free),
            quarantined: self.capacity.remaining(self.usable()),
            jobs,
        }
    }

    fn new_id(&self) -> u64 {
        loop {
            let id = fastrand::u64(1..(1 << 53));
            if !self.jobs.iter().any(|j| j.id == id)
                && !self.storage.dir(id).exists()
                && !self.storage.has_record(id)
                && !self.history.iter().any(|v| v.info.id == id)
            {
                return id;
            }
        }
    }

    pub fn hold(&mut self, name: String, resources: Resources) -> Result<u64> {
        ensure!(!name.trim().is_empty(), "hold name must not be empty");
        ensure!(
            resources.cpus > 0 || resources.mem_gb > 0 || resources.gpus > 0,
            "request at least one resource"
        );
        ensure!(
            resources.fits(self.usable()),
            "request exceeds usable daemon capacity"
        );
        let id = self.new_id();
        self.jobs.push(Job {
            id,
            timing: model::Timing {
                submitted_ms: Some(now_ms()),
                ..Default::default()
            },
            state: JobState::Submitted {
                spec: PreparedJob {
                    execution: Execution::Manual,
                    name,
                    resources,
                    priority: 0,
                },
                phase: Phase::Queued,
            },
        });
        Ok(id)
    }

    pub fn release(&mut self, id: u64) -> Result<()> {
        self.transition(id, Job::release)
    }

    pub fn stage(&mut self) -> Result<StagedJob> {
        let id = self.new_id();
        let dir = self.storage.stage(id)?;
        let name = id.to_string();
        let job = Job {
            id,
            timing: model::Timing::default(),
            state: JobState::Staging,
        };
        self.storage.record_status(&job.view());
        self.jobs.push(job);
        Ok(StagedJob { id, name, dir })
    }

    pub fn submit(&mut self, req: model::SubmitJobOptions) -> Result<()> {
        let id = req.id;
        let index = self.jobs.iter().position(|job| job.id == id);
        let dir = if let Some(i) = index {
            let job = &self.jobs[i];
            ensure!(
                matches!(job.state, JobState::Staging),
                "job {id} is not staged"
            );
            self.storage.dir(id)
        } else {
            self.storage.previous(id)?
        };
        let prepared = prepare_job(&super::storage::job_inputs(&dir)?, &req)?;
        ensure!(
            prepared.resources.fits(self.usable()),
            "request exceeds usable daemon capacity"
        );
        let job = Job {
            id,
            timing: model::Timing {
                submitted_ms: Some(now_ms()),
                ..Default::default()
            },
            state: JobState::Submitted {
                spec: prepared,
                phase: Phase::Queued,
            },
        };
        self.storage.record_status(&job.view());
        // Use submission order for FIFO ties.
        if let Some(i) = index {
            self.jobs.remove(i);
        } else {
            self.history.remove(id);
        }
        self.jobs.push(job);
        Ok(())
    }

    pub fn cancel_queued(&mut self, id: u64) -> Result<()> {
        if self.history.iter().any(|v| {
            v.info.id == id && !v.info.manual && v.info.status == model::JobStatus::Cancelled
        }) {
            return Ok(());
        }
        self.transition(id, Job::cancel_queued)
    }
    pub fn cancelled_by_runner(&mut self, id: u64) -> Result<()> {
        self.transition(id, |job| job.finish(None))
    }
    pub fn finish(&mut self, id: u64, outcome: Outcome) -> Result<()> {
        self.transition(id, |job| job.finish(Some(outcome)))
    }
    fn usable(&self) -> Resources {
        self.jobs
            .iter()
            .fold(self.capacity, |capacity, job| match job.submitted() {
                Some((spec, Phase::Quarantined(..))) => capacity.remaining(spec.resources),
                _ => capacity,
            })
    }
    pub fn blocked(&self) -> Vec<u64> {
        let usable = self.usable();
        self.jobs
            .iter()
            .filter_map(Job::candidate)
            .filter(|c| !c.needs.fits(usable))
            .map(|c| c.id)
            .collect()
    }

    pub fn fail_blocked(&mut self, id: u64) -> Result<()> {
        self.transition(id, |job| {
            let JobState::Submitted { phase, .. } = &mut job.state else {
                anyhow::bail!("job not submitted")
            };
            ensure!(matches!(phase, Phase::Queued), "job not queued");
            *phase = Phase::Finished(Outcome::CapacityLost);
            Ok(())
        })
    }

    pub fn schedule(
        &mut self,
        select: impl FnOnce(&[usize]) -> String,
    ) -> Result<Option<Scheduled>> {
        let running = self.jobs.iter().filter_map(Job::reservation);
        let queued = self.jobs.iter().filter_map(Job::candidate);
        let Some((id, devices)) = scheduler::pick(self.capacity, running, queued) else {
            return Ok(None);
        };
        let dir = self.storage.dir(id);
        self.transition(id, |job| job.launch(dir, devices, select))
            .map(Some)
    }
}
#[cfg(test)]
mod tests;
