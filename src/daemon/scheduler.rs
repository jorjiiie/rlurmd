//! Pure scheduling policy. Candidates arrive in submission order.
use std::cmp::Reverse;
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Resources {
    pub cpus: usize,
    pub mem_gb: usize,
    pub gpus: usize,
}

impl Resources {
    pub fn remaining(self, used: Self) -> Self {
        Self {
            cpus: self.cpus - used.cpus,
            mem_gb: self.mem_gb - used.mem_gb,
            gpus: self.gpus - used.gpus,
        }
    }
    pub fn fits(self, capacity: Self) -> bool {
        self.cpus <= capacity.cpus && self.mem_gb <= capacity.mem_gb && self.gpus <= capacity.gpus
    }
}

pub(super) struct Candidate {
    pub id: u64,
    pub priority: i32,
    pub needs: Resources,
}

pub(super) fn pick<'a>(
    capacity: Resources,
    running: impl Iterator<Item = (Resources, &'a [usize])>,
    queued: impl Iterator<Item = Candidate>,
) -> Option<(u64, Vec<usize>)> {
    let mut available = capacity;
    let mut busy = BTreeSet::new();
    for (reserved, devices) in running {
        available = available.remaining(reserved);
        busy.extend(devices.iter().copied());
    }
    let job = queued
        .filter(|job| job.needs.fits(available))
        .min_by_key(|job| Reverse(job.priority))?;
    let devices = (0..capacity.gpus)
        .filter(|i| !busy.contains(i))
        .take(job.needs.gpus)
        .collect();
    Some((job.id, devices))
}

#[test]
fn fits_before_priority_then_fifo_with_fragmented_devices() {
    let capacity = Resources {
        cpus: 4,
        mem_gb: 8,
        gpus: 3,
    };
    let used = Resources {
        cpus: 1,
        mem_gb: 2,
        gpus: 1,
    };
    let needs = Resources {
        cpus: 3,
        mem_gb: 6,
        gpus: 2,
    };
    let candidates = [
        Candidate {
            id: 1,
            priority: 5,
            needs: capacity,
        },
        Candidate {
            id: 2,
            priority: i32::MIN,
            needs,
        },
        Candidate {
            id: 3,
            priority: -1,
            needs,
        },
        Candidate {
            id: 4,
            priority: -1,
            needs,
        },
    ];
    assert_eq!(
        pick(
            capacity,
            std::iter::once((used, &[1][..])),
            candidates.into_iter()
        ),
        Some((3, vec![0, 2]))
    );
}
