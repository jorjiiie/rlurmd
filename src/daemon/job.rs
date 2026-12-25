use super::scheduler::{Candidate, Resources};
use crate::model::{JobInfo, JobStatus, Outcome};
use anyhow::{Result, bail, ensure};
use std::path::PathBuf;

pub(super) struct PreparedJob {
    pub python: String,
    pub name: String,
    pub priority: i32,
    pub resources: Resources,
}

pub(super) struct Job {
    pub id: u64,
    pub dir: PathBuf,
    pub state: JobState,
}

pub(super) enum JobState {
    Staging,
    Submitted { spec: PreparedJob, phase: Phase },
}

pub(super) enum Phase {
    Queued,
    Running(Vec<usize>),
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
            Some(Phase::Running(_)) => (JobStatus::Running, None),
            Some(Phase::Cancelled) => (JobStatus::Cancelled, None),
            Some(Phase::Finished(Outcome::Exit(0))) => (JobStatus::Done, Some(Outcome::Exit(0))),
            Some(Phase::Finished(o) | Phase::Quarantined(_, o)) => {
                (JobStatus::Failed, Some(o.clone()))
            }
        };
        JobInfo {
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
        let (spec, Phase::Running(devices) | Phase::Quarantined(devices, _)) = self.submitted()?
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
        let JobState::Submitted { phase, .. } = &mut self.state else {
            bail!("job {} is staged, not queued or running", self.id)
        };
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
    pub fn launch(&mut self, devices: Vec<usize>) -> Result<Launch> {
        let JobState::Submitted { spec, phase } = &mut self.state else {
            bail!("not submitted")
        };
        ensure!(matches!(phase, Phase::Queued), "job is not queued");
        *phase = Phase::Running(devices.clone());
        Ok(Launch {
            id: self.id,
            dir: self.dir.clone(),
            python: spec.python.clone(),
            resources: spec.resources,
            devices,
        })
    }
}
