use super::scheduler::{Candidate, Resources};
use crate::model::{JobInfo, JobStatus, Outcome};
use anyhow::{Result, bail, ensure};
use std::path::PathBuf;

pub(super) enum Execution {
    Python(String),
    Manual,
}
pub(super) enum Scheduled {
    Process(Launch),
    Granted(u64),
}
pub(super) struct PreparedJob {
    pub execution: Execution,
    pub name: String,
    pub priority: i32,
    pub resources: Resources,
}

pub(super) struct Job {
    pub id: u64,
    pub state: JobState,
    pub timing: crate::model::Timing,
}

pub(super) enum JobState {
    Staging,
    Submitted { spec: PreparedJob, phase: Phase },
}

pub(super) enum Phase {
    Queued,
    Running(Vec<usize>),
    Held(Vec<usize>, String),
    Cancelled,
    Finished(Outcome),
    Quarantined(Vec<usize>, Outcome),
}

pub struct Launch {
    pub id: u64,
    pub dir: PathBuf,
    pub python: String,
    pub devices: Vec<usize>,
    pub(super) resources: Resources,
}

impl Job {
    pub fn submitted(&self) -> Option<(&PreparedJob, &Phase)> {
        match &self.state {
            JobState::Staging => None,
            JobState::Submitted { spec, phase } => Some((spec, phase)),
        }
    }

    pub fn to_info(&self) -> JobInfo {
        let (spec, phase) = self.submitted().unzip();
        let (status, outcome) = match phase {
            None => (JobStatus::Staging, None),
            Some(Phase::Queued) => (JobStatus::Queued, None),
            Some(Phase::Running(_) | Phase::Held(..)) => (JobStatus::Running, None),
            Some(Phase::Cancelled) => (JobStatus::Cancelled, None),
            Some(Phase::Finished(o @ (Outcome::Exit(0) | Outcome::Released))) => {
                (JobStatus::Done, Some(o.clone()))
            }
            Some(Phase::Finished(o) | Phase::Quarantined(_, o)) => {
                (JobStatus::Failed, Some(o.clone()))
            }
        };
        let manual = spec.is_some_and(|s| matches!(s.execution, Execution::Manual));
        let cuda_visible_devices = match phase {
            Some(Phase::Held(_, cuda)) => Some(cuda.clone()),
            _ => None,
        };
        JobInfo {
            previous_session: false,
            manual,
            cuda_visible_devices,
            id: self.id,
            status,
            outcome,
            name: spec.map_or_else(|| self.id.to_string(), |s| s.name.clone()),
            priority: spec.map_or(0, |s| s.priority),
            cpus: spec.map(|s| s.resources.cpus),
            mem_gb: spec.map(|s| s.resources.mem_gb),
            gpus: spec.map_or(0, |s| s.resources.gpus),
        }
    }
    pub fn view(&self) -> crate::model::JobView {
        crate::model::JobView {
            info: self.to_info(),
            timing: self.timing.clone(),
            gpu_slots: self
                .reservation()
                .map_or_else(Vec::new, |(_, slots)| slots.to_vec()),
            quarantined: matches!(self.submitted(), Some((_, Phase::Quarantined(..)))),
        }
    }

    pub fn candidate(&self) -> Option<Candidate> {
        let (spec, Phase::Queued) = self.submitted()? else {
            return None;
        };
        Some(Candidate {
            id: self.id,
            priority: spec.priority,
            needs: spec.resources,
        })
    }
    pub fn reservation(&self) -> Option<(Resources, &[usize])> {
        let (
            spec,
            Phase::Running(devices) | Phase::Held(devices, _) | Phase::Quarantined(devices, _),
        ) = self.submitted()?
        else {
            return None;
        };
        Some((spec.resources, devices))
    }
    pub fn reprioritize(&mut self, priority: i32) -> Result<()> {
        let JobState::Submitted {
            spec,
            phase: Phase::Queued,
        } = &mut self.state
        else {
            bail!("only queued jobs can change priority")
        };
        spec.priority = priority;
        Ok(())
    }
    pub fn cancel_queued(&mut self) -> Result<()> {
        let JobState::Submitted { phase, spec } = &mut self.state else {
            bail!("job {} is staged, not queued or running", self.id)
        };
        ensure!(
            matches!(spec.execution, Execution::Python(_)),
            "use release for manual holds"
        );
        match phase {
            Phase::Queued | Phase::Cancelled => *phase = Phase::Cancelled,
            Phase::Running(_) => bail!("runner must finish first"),
            _ => bail!("job {} has already finished", self.id),
        }
        Ok(())
    }
    pub fn finish(&mut self, outcome: Option<Outcome>) -> Result<()> {
        let JobState::Submitted { phase, .. } = &mut self.state else {
            bail!("not submitted")
        };
        let Phase::Running(devices) = phase else {
            bail!("job is not running")
        };
        *phase = match outcome {
            Some(o @ Outcome::RunnerError(_)) => Phase::Quarantined(std::mem::take(devices), o),
            Some(o) => Phase::Finished(o),
            None => Phase::Cancelled,
        };
        Ok(())
    }
    pub fn release(&mut self) -> Result<()> {
        let JobState::Submitted { spec, phase } = &mut self.state else {
            bail!("not a manual hold")
        };
        ensure!(
            matches!(spec.execution, Execution::Manual),
            "not a manual hold"
        );
        *phase = match phase {
            Phase::Queued => Phase::Cancelled,
            Phase::Held(..) => Phase::Finished(Outcome::Released),
            _ => bail!("hold is no longer active"),
        };
        Ok(())
    }

    pub fn launch(
        &mut self,
        dir: PathBuf,
        devices: Vec<usize>,
        select: impl FnOnce(&[usize]) -> String,
    ) -> Result<Scheduled> {
        let JobState::Submitted { spec, phase } = &mut self.state else {
            bail!("not submitted")
        };
        ensure!(matches!(phase, Phase::Queued), "job is not queued");
        let python = match &spec.execution {
            Execution::Manual => {
                let cuda = select(&devices);
                *phase = Phase::Held(devices, cuda);
                return Ok(Scheduled::Granted(self.id));
            }
            Execution::Python(python) => python.clone(),
        };
        *phase = Phase::Running(devices.clone());
        Ok(Scheduled::Process(Launch {
            id: self.id,
            dir,
            python,
            resources: spec.resources,
            devices,
        }))
    }
}
