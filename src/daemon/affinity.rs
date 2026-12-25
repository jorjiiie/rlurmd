//! Keep selected physical cores out of the inherited job affinity mask.
use anyhow::Result;
use std::process::Command;

#[derive(Default)]
pub(super) struct Affinity {
    #[cfg(target_os = "linux")]
    mask: Option<libc::cpu_set_t>,
}

impl Affinity {
    pub(super) fn reserve(count: usize, capacity: &mut usize) -> Result<Self> {
        if count == 0 {
            return Ok(Self::default());
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = capacity;
            anyhow::bail!("--reserve-cores requires Linux");
        }
        #[cfg(target_os = "linux")]
        {
            use anyhow::Context;
            let mut mask: libc::cpu_set_t = unsafe { std::mem::zeroed() };
            if unsafe { libc::sched_getaffinity(0, size_of_val(&mask), &mut mask) } != 0 {
                return Err(std::io::Error::last_os_error()).context("reading CPU affinity");
            }
            // The kernel prints the same canonical sibling list for every
            // thread of a core, even if our inherited mask excludes some.
            let mut topology = Vec::new();
            for cpu in 0..libc::CPU_SETSIZE as usize {
                if !unsafe { libc::CPU_ISSET(cpu, &mask) } {
                    continue;
                }
                let path =
                    format!("/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list");
                let siblings =
                    std::fs::read_to_string(&path).with_context(|| format!("reading {path}"))?;
                topology.push((cpu, siblings));
            }
            let (excluded, available) = plan(&topology, count, *capacity)?;
            for &cpu in &excluded {
                unsafe { libc::CPU_CLR(cpu, &mut mask) };
            }
            *capacity = available;
            warn!(
                "reserved {count} physical cores (logical CPUs {excluded:?}), scheduling up to {capacity} CPU threads"
            );
            Ok(Self { mask: Some(mask) })
        }
    }

    pub(super) fn apply(&self, command: &mut Command) {
        #[cfg(not(target_os = "linux"))]
        let _ = command;
        #[cfg(target_os = "linux")]
        if let Some(mask) = self.mask {
            use std::os::unix::process::CommandExt;
            // Only the forked child changes its affinity. No allocations or
            // locks in pre_exec, and a failed syscall prevents exec.
            unsafe {
                command.pre_exec(move || {
                    if libc::sched_setaffinity(0, size_of_val(&mask), &mask) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
    }
}

// Input contains only allowed CPUs, in ascending order.
#[cfg(any(target_os = "linux", test))]
fn plan(
    topology: &[(usize, String)],
    count: usize,
    capacity: usize,
) -> Result<(Vec<usize>, usize)> {
    let mut reserved = std::collections::HashSet::new();
    let mut excluded = Vec::new();
    for (cpu, siblings) in topology {
        let key = siblings.trim();
        anyhow::ensure!(!key.is_empty(), "missing topology for CPU {cpu}");
        if reserved.len() < count || reserved.contains(key) {
            reserved.insert(key);
            excluded.push(*cpu);
        }
    }
    let available = topology.len() - excluded.len();
    anyhow::ensure!(
        available > 0,
        "--reserve-cores {count} leaves no CPUs for jobs"
    );
    Ok((excluded, capacity.min(available)))
}

#[test]
fn sparse_topology_respects_siblings_and_capacity() {
    let cpus = [
        (1, "1,9".into()),
        (4, "4".into()),
        (9, "1,9".into()),
        (13, "5,13".into()),
    ];
    assert_eq!(plan(&cpus, 1, 8).unwrap(), (vec![1, 9], 2));
    assert_eq!(plan(&cpus, 1, 1).unwrap(), (vec![1, 9], 1));
    assert_eq!(plan(&cpus, 2, 8).unwrap(), (vec![1, 4, 9], 1));
    assert!(plan(&cpus, 3, 8).is_err());
    assert!(plan(&[(0, " ".into()), (1, "1".into())], 1, 2).is_err());
}
