use super::{
    Config,
    job::{Job, JobState, Launch, Phase},
    job_config::prepare_job,
    scheduler::{self, Resources},
    storage::Storage,
};
use crate::model::{self, JobInfo, JobRef, Outcome, StagedJob};
use anyhow::{Context, Result, ensure};
use std::path::PathBuf;

pub struct Queue {
    capacity: Resources,
    storage: Storage,
    jobs: Vec<Job>,
}
impl Queue {
    pub fn new(root: PathBuf, config: Config) -> Result<Self> {
        ensure!(
            config.memory > 0 && config.cores > 0,
            "memory and cores must be positive"
        );
        Ok(Self {
            capacity: Resources {
                cpus: config.cores,
                mem_gb: config.memory,
                gpus: config.gpus,
            },
            storage: Storage::new(root)?,
            jobs: Vec::new(),
        })
    }

    fn transition<T>(&mut self, id: u64, change: impl FnOnce(&mut Job) -> Result<T>) -> Result<T> {
        let job = self
            .jobs
            .iter_mut()
            .find(|j| j.id == id)
            .context("job not found")?;
        let result = change(job)?;
        self.storage.record_status(&job.to_info());
        Ok(result)
    }

    pub fn resolve(&self, reference: &JobRef) -> Result<u64> {
        let name = match reference {
            JobRef::Id(id) => return Ok(*id),
            JobRef::Name(name) => name,
        };
        let mut matches = self.jobs.iter().filter(|job| {
            matches!(job.submitted(), Some((spec, Phase::Queued | Phase::Running(_))) if spec.name == *name)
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
            .context("job not found")
    }
    pub fn priority(&mut self, id: u64, value: i32) -> Result<()> {
        self.transition(id, |job| job.reprioritize(value))
    }
    pub fn list(&self) -> Vec<JobInfo> {
        self.jobs.iter().map(Job::to_info).collect()
    }

    pub fn stage(&mut self) -> Result<StagedJob> {
        let (id, dir) = self.storage.stage()?;
        let name = id.to_string();
        let job = Job {
            id,
            dir: dir.clone(),
            state: JobState::Staging,
        };
        self.storage.record_status(&job.to_info());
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
            job.dir.clone()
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
            dir,
            state: JobState::Submitted {
                spec: prepared,
                phase: Phase::Queued,
            },
        };
        self.storage.record_status(&job.to_info());
        // Use submission order for FIFO ties.
        if let Some(i) = index {
            self.jobs.remove(i);
        }
        self.jobs.push(job);
        Ok(())
    }

    pub fn cancel_queued(&mut self, id: u64) -> Result<()> {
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
    pub fn fail_blocked(&mut self) -> Vec<u64> {
        let usable = self.usable();
        let mut failed = Vec::new();
        for job in &mut self.jobs {
            if let JobState::Submitted { spec, phase } = &mut job.state
                && matches!(phase, Phase::Queued)
                && !spec.resources.fits(usable)
            {
                *phase = Phase::Finished(Outcome::CapacityLost);
                self.storage.record_status(&job.to_info());
                failed.push(job.id);
            }
        }
        failed
    }
    pub fn schedule(&mut self) -> Result<Option<Launch>> {
        let running = self.jobs.iter().filter_map(Job::reservation);
        let queued = self.jobs.iter().filter_map(Job::candidate);
        let Some((id, devices)) = scheduler::pick(self.capacity, running, queued) else {
            return Ok(None);
        };
        self.transition(id, |job| job.launch(devices)).map(Some)
    }
}
#[cfg(test)]
mod tests;
