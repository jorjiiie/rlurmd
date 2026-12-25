//! Linux system counters. Only the sampler thread touches procfs and the journal.
mod gpu;

use crate::model::HostSample;
use anyhow::{Context, Result, ensure};
use std::{
    collections::VecDeque,
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const KEEP: usize = 300;
const LIMIT: u64 = 32 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Monitor {
    history: Arc<Mutex<VecDeque<HostSample>>>,
    stop: Option<mpsc::Sender<()>>,
    gpu: Option<tokio::task::JoinHandle<()>>,
}

impl Monitor {
    pub fn latest(&self) -> Option<HostSample> {
        self.history.lock().ok()?.back().cloned()
    }
    pub fn history(&self) -> Vec<HostSample> {
        self.history
            .lock()
            .map(|h| h.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn start(&mut self, root: &Path, devices: &str) {
        let (stop, rx) = mpsc::channel();
        let history = self.history.clone();
        let root = root.to_owned();
        let (gpu, readings) = gpu::start(devices);
        self.gpu = gpu;
        self.stop = Some(stop);
        if let Err(e) = std::thread::Builder::new()
            .name("host-metrics".into())
            .spawn(move || {
                let mut last = None;
                let mut read_failed = false;
                let mut log_failed = false;
                loop {
                    let tick = Instant::now();
                    match read(&mut last) {
                        Ok(mut sample) => {
                            read_failed = false;
                            sample.gpus = readings.latest();
                            if let Ok(mut h) = history.lock() {
                                if h.len() == KEEP {
                                    h.pop_front();
                                }
                                h.push_back(sample.clone());
                            }
                            match append(&root, &sample, LIMIT) {
                                Ok(()) => log_failed = false,
                                Err(e) if !log_failed => {
                                    warn!("host metrics: cannot record samples: {e:#}");
                                    log_failed = true;
                                }
                                Err(_) => {}
                            }
                        }
                        Err(e) => {
                            if !read_failed {
                                warn!("host metrics: {e:#}");
                            }
                            read_failed = true;
                        }
                    }
                    if !matches!(
                        rx.recv_timeout(Duration::from_secs(1).saturating_sub(tick.elapsed())),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ) {
                        break;
                    }
                }
            })
        {
            warn!("host metrics unavailable: {e}");
        }
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(task) = self.gpu.take() {
            task.abort();
        }
    }
}

fn append(root: &Path, sample: &HostSample, limit: u64) -> Result<()> {
    let path = root.join("host.jsonl");
    let mut row = serde_json::to_vec(sample)?;
    row.push(b'\n');
    let open = || {
        OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
    };
    let mut file = open()?;
    let meta = file.metadata()?;
    ensure!(meta.is_file(), "expected a regular host.jsonl file");
    if meta.len() + row.len() as u64 > limit {
        fs::rename(&path, root.join("host.previous.jsonl"))?;
        file = open()?;
    }
    file.write_all(&row)?;
    Ok(())
}

#[derive(Clone, Copy)]
struct Cpu {
    busy: u64,
    idle: u64,
    wait: u64,
}

impl Cpu {
    fn parse(stat: &str) -> Option<Self> {
        let mut fields = stat.lines().next()?.split_whitespace();
        if fields.next()? != "cpu" {
            return None;
        }
        // user and nice already include guest and guest_nice.
        let mut n = || fields.next()?.parse::<u64>().ok();
        let busy = n()?.checked_add(n()?)?.checked_add(n()?)?;
        let idle = n()?;
        let wait = n()?;
        let busy = busy
            .checked_add(n()?)?
            .checked_add(n()?)?
            .checked_add(n()?)?;
        Some(Self { busy, idle, wait })
    }

    fn percentages(self, old: Self) -> Option<(f64, f64)> {
        let busy = self.busy.checked_sub(old.busy)?;
        let wait = self.wait.checked_sub(old.wait)?;
        let total = busy
            .checked_add(wait)?
            .checked_add(self.idle.checked_sub(old.idle)?)?;
        if total == 0 {
            return None;
        }
        Some((
            busy as f64 * 100. / total as f64,
            wait as f64 * 100. / total as f64,
        ))
    }
}

fn field(text: &str, key: &str) -> Result<u64> {
    text.lines()
        .find_map(|line| {
            let mut words = line.split_whitespace();
            if words.next()? != key {
                return None;
            }
            words.next()?.parse().ok()
        })
        .with_context(|| format!("missing or invalid {key}"))
}

fn read(last: &mut Option<Cpu>) -> Result<HostSample> {
    let stat = fs::read_to_string("/proc/stat").context("/proc/stat")?;
    let mem = fs::read_to_string("/proc/meminfo").context("/proc/meminfo")?;
    let load = fs::read_to_string("/proc/loadavg").context("/proc/loadavg")?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
    let current = Cpu::parse(&stat).context("invalid /proc/stat CPU counters")?;
    let rates = last
        .replace(current)
        .and_then(|old| current.percentages(old));
    let bytes = |key| {
        field(&mem, key)?
            .checked_mul(1024)
            .context("memory counter overflow")
    };
    let memory_total_bytes = bytes("MemTotal:")?;
    let swap_total_bytes = bytes("SwapTotal:")?;
    let mut words = load.split_whitespace();
    let mut avg = || -> Result<f64> { Ok(words.next().context("missing load average")?.parse()?) };
    let load = [avg()?, avg()?, avg()?];
    let (running, tasks) = words
        .next()
        .and_then(|s| s.split_once('/'))
        .context("missing task count")?;
    Ok(HostSample {
        unix_ms: now,
        cpu_percent: rates.map(|v| v.0),
        iowait_percent: rates.map(|v| v.1),
        memory_total_bytes,
        memory_bytes: memory_total_bytes.saturating_sub(bytes("MemAvailable:")?),
        swap_total_bytes,
        swap_bytes: swap_total_bytes.saturating_sub(bytes("SwapFree:")?),
        load,
        running: running.parse()?,
        tasks: tasks.parse()?,
        blocked: field(&stat, "procs_blocked")?,
        context_switches: field(&stat, "ctxt")?,
        gpus: vec![],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excludes_guest_and_wait_and_handles_reset() {
        let first = Cpu::parse("cpu 10 4 5 100 7 2 3 1 8 2").unwrap();
        let second = Cpu::parse("cpu 25 4 8 170 17 3 4 1 21 2").unwrap();
        assert_eq!(second.percentages(first), Some((20., 10.)));
        assert_eq!(first.percentages(second), None);
        assert_eq!(first.percentages(first), None);
        assert!(Cpu::parse("cpu 100").is_none());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn rotation_keeps_complete_rows_and_refuses_symlinks() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let row = read(&mut None)?;
        let active = root.join("host.jsonl");
        let prev = root.join("host.previous.jsonl");
        append(root, &row, LIMIT)?;
        let bytes = fs::read(&active)?;
        assert_eq!(bytes.last(), Some(&b'\n'));
        append(root, &row, bytes.len() as u64)?;
        assert_eq!(fs::read(&prev)?, bytes);
        assert_eq!(fs::read(&active)?, bytes);
        fs::remove_file(&active)?;
        std::os::unix::fs::symlink(&prev, &active)?;
        assert!(append(root, &row, LIMIT).is_err());
        assert_eq!(fs::read(&prev)?, bytes);
        Ok(())
    }
}
