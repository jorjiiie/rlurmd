//! One bounded metadata cache for disk snapshots and live completions.
//! No job in this collection may own a scheduler reservation.
use crate::model::{JobStatus, JobView, Outcome};
use std::collections::BTreeMap;
use std::mem::size_of;

const BUDGET: usize = 20 * 1024 * 1024;

pub(super) struct History {
    // Record modification time at startup, then monotonically increasing
    // keys for completions (including ties or a backwards clock adjustment).
    entries: BTreeMap<(u128, u64), JobView>,
    bytes: usize,
    pub revision: u64,
}

fn cost(job: &JobView) -> usize {
    let diagnostic = match &job.info.outcome {
        Some(Outcome::LaunchError(s) | Outcome::RunnerError(s)) => s.capacity(),
        _ => 0,
    };
    // Allow for partially filled tree nodes. This budgets retained metadata,
    // not allocator overhead or temporary response buffers.
    2 * size_of::<((u128, u64), JobView)>()
        + job.info.name.capacity()
        + diagnostic
        + job.gpu_slots.capacity() * size_of::<usize>()
}

impl History {
    pub fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
            bytes: 0,
            revision: fastrand::u64(1..(1 << 53)),
        }
    }

    pub fn restore(&mut self, mut job: JobView, modified: u128) {
        job.info.previous_session = true;
        job.info.cuda_visible_devices = None;
        job.quarantined = false;
        job.info.status = match job.info.status {
            JobStatus::Running => JobStatus::Interrupted,
            JobStatus::Queued => JobStatus::Abandoned,
            status => status,
        };
        self.insert(job, modified, BUDGET);
    }

    pub fn complete(&mut self, job: JobView) {
        let next = self
            .entries
            .last_key_value()
            .map_or(0, |((key, _), _)| key + 1);
        self.insert(job, next, BUDGET);
    }

    fn insert(&mut self, job: JobView, order: u128, budget: usize) {
        let key = (order, job.info.id);
        self.bytes += cost(&job);
        if let Some(old) = self.entries.insert(key, job) {
            self.bytes -= cost(&old);
        }
        while self.bytes > budget {
            if let Some((_, old)) = self.entries.pop_first() {
                self.bytes -= cost(&old);
            }
        }
        self.revision += 1;
    }

    pub fn remove(&mut self, id: u64) {
        if let Some(key) = self.entries.keys().find(|(_, job)| *job == id).copied()
            && let Some(old) = self.entries.remove(&key)
        {
            self.bytes -= cost(&old);
            self.revision += 1;
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &JobView> {
        self.entries.values().rev()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn legacy(id: u64) -> JobView {
        serde_json::from_value(serde_json::json!({
            "id": id, "name":"test", "priority":0, "status":"done",
            "cpus":1,"mem_gb":2,"gpus":1,"outcome":{"exit":0}
        }))
        .unwrap()
    }

    #[test]
    fn newest_fit_regardless_of_directory_order() {
        let mut history = History::new();
        let budget = 2 * cost(&legacy(1));
        for id in [3, 1, 2] {
            history.insert(legacy(id), id.into(), budget);
        }
        assert_eq!(
            history.iter().map(|j| j.info.id).collect::<Vec<_>>(),
            [3, 2]
        );
        let mut large = legacy(4);
        large.info.outcome = Some(Outcome::LaunchError("a".repeat(budget)));
        history.insert(large, 0, budget);
        assert_eq!(history.iter().count(), 2);
        history.remove(2);
        history.remove(3);
        assert_eq!(history.bytes, 0);
    }

    #[test]
    fn restore_does_not_reinstate_allocations() {
        let mut history = History::new();
        let mut old = legacy(1);
        old.info.status = JobStatus::Running;
        old.quarantined = true;
        history.restore(old, 10);
        history.complete(legacy(2));
        let views: Vec<_> = history.iter().collect();
        assert_eq!(views[0].info.id, 2);
        assert!(views[1].info.previous_session);
        assert_eq!(views[1].info.status, JobStatus::Interrupted);
        assert!(!views[1].quarantined);
        assert_eq!(views[1].timing.finished_ms, None);
    }
}
