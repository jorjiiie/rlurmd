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

#[test]
fn randomized_schedules_match_first_best_fit_and_never_reuse_devices() {
    let mut rng = fastrand::Rng::with_seed(42);
    let capacity = Resources {
        cpus: 16,
        mem_gb: 64,
        gpus: 8,
    };
    for _ in 0..1000 {
        let mut devices: Vec<_> = (0..capacity.gpus).collect();
        rng.shuffle(&mut devices);
        devices.truncate(rng.usize(0..=capacity.gpus));
        let used = Resources {
            cpus: rng.usize(1..=capacity.cpus),
            mem_gb: rng.usize(1..=capacity.mem_gb),
            gpus: devices.len(),
        };
        let queue: Vec<_> = (0..rng.u64(0..20))
            .map(|id| Candidate {
                id,
                priority: rng.i32(-2..=2),
                needs: Resources {
                    cpus: rng.usize(1..=capacity.cpus),
                    mem_gb: rng.usize(1..=capacity.mem_gb),
                    gpus: rng.usize(0..=capacity.gpus),
                },
            })
            .collect();
        let mut expected: Option<&Candidate> = None;
        for job in &queue {
            if job.needs.cpus + used.cpus <= capacity.cpus
                && job.needs.mem_gb + used.mem_gb <= capacity.mem_gb
                && job.needs.gpus + used.gpus <= capacity.gpus
                && expected.is_none_or(|best| job.priority > best.priority)
            {
                expected = Some(job);
            }
        }
        let best = expected.map(|j| (j.id, j.needs.gpus));
        let actual = pick(
            capacity,
            std::iter::once((used, devices.as_slice())),
            queue.into_iter(),
        );
        assert_eq!(actual.as_ref().map(|(id, slots)| (*id, slots.len())), best);
        if let Some((_, slots)) = actual {
            assert!(
                slots
                    .iter()
                    .all(|gpu| *gpu < capacity.gpus && !devices.contains(gpu))
            );
            assert_eq!(slots.iter().collect::<BTreeSet<_>>().len(), slots.len());
        }
    }
}
