use anyhow::Result;
use std::{
    fs,
    io::{self, Read, Write},
    os::fd::{AsFd, OwnedFd},
    os::unix::net::UnixStream,
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

// A single read per file keeps related counters from the same kernel snapshot.
#[derive(Default)]
struct Snapshot {
    cpu: Option<String>,
    memory: Option<String>,
    peak: Option<String>,
    events: Option<String>,
    memory_stat: Option<String>,
    io: Option<String>,
    tasks: Option<String>,
    pids_events: Option<String>,
    cpu_pressure: Option<String>,
    memory_pressure: Option<String>,
    io_pressure: Option<String>,
}

impl Snapshot {
    fn read(dir: &Path) -> Self {
        let read = |name: &str| fs::read_to_string(dir.join(name)).ok();
        Self {
            cpu: read("cpu.stat"),
            memory: read("memory.current"),
            peak: read("memory.peak"),
            events: read("memory.events"),
            memory_stat: read("memory.stat"),
            io: read("io.stat"),
            tasks: read("pids.current"),
            pids_events: read("pids.events"),
            cpu_pressure: read("cpu.pressure"),
            memory_pressure: read("memory.pressure"),
            io_pressure: read("io.pressure"),
        }
    }

    fn counters(&self) -> [(&'static str, Option<u64>); 19] {
        let number = |s: &Option<String>| s.as_ref()?.trim().parse().ok();
        let field = |s: &Option<String>, key: &str| {
            s.as_ref()?.lines().find_map(|line| {
                let mut words = line.split_whitespace();
                (words.next()? == key).then_some(())?;
                words.next()?.parse().ok()
            })
        };
        let total = |prefix: &str| {
            self.io
                .as_ref()?
                .split_whitespace()
                .filter_map(|s| s.strip_prefix(prefix))
                .try_fold(0u64, |sum, v| sum.checked_add(v.parse().ok()?))
        };
        // PSI "some" counts time with at least one task stalled.
        let pressure = |s: &Option<String>| {
            let line = s.as_ref()?.lines().find(|line| line.starts_with("some "))?;
            line.split_whitespace()
                .find_map(|v| v.strip_prefix("total=")?.parse().ok())
        };
        [
            ("cpu_usec", field(&self.cpu, "usage_usec")),
            ("memory_bytes", number(&self.memory)),
            ("peak_memory_bytes", number(&self.peak)),
            ("oom_kills", field(&self.events, "oom_kill")),
            ("read_bytes", total("rbytes=")),
            ("write_bytes", total("wbytes=")),
            ("tasks", number(&self.tasks)),
            ("pids_limit_hits", field(&self.pids_events, "max")),
            ("cpu_throttled_usec", field(&self.cpu, "throttled_usec")),
            ("cpu_user_usec", field(&self.cpu, "user_usec")),
            ("cpu_system_usec", field(&self.cpu, "system_usec")),
            ("anon_bytes", field(&self.memory_stat, "anon")),
            ("file_bytes", field(&self.memory_stat, "file")),
            ("major_faults", field(&self.memory_stat, "pgmajfault")),
            ("read_ops", total("rios=")),
            ("write_ops", total("wios=")),
            ("cpu_stall_usec", pressure(&self.cpu_pressure)),
            ("memory_stall_usec", pressure(&self.memory_pressure)),
            ("io_stall_usec", pressure(&self.io_pressure)),
        ]
    }
}

#[test]
fn parses_cumulative_counters_and_gauges() {
    let sample = Snapshot {
        cpu: Some("usage_usec 70\nsystem_usec 5\nuser_usec 65".into()),
        io: Some(
            "8:1 rbytes=20 wbytes=4 rios=2 wios=1\n8:2 wbytes=7 rbytes=3 rios=1 wios=4".into(),
        ),
        memory_stat: Some("anon 1024\nfile 2048\npgmajfault 7".into()),
        peak: Some("4096\n".into()),
        events: Some("oom_kill 0".into()),
        tasks: Some("3".into()),
        pids_events: Some("max 2".into()),
        cpu_pressure: Some("full total=4\nsome avg10=0.15 total=100".into()),
        ..Default::default()
    };
    let data: std::collections::HashMap<_, _> = sample.counters().into_iter().collect();
    assert_eq!(data.len(), sample.counters().len());
    for (name, value) in [
        ("cpu_usec", 70),
        ("cpu_system_usec", 5),
        ("cpu_user_usec", 65),
        ("peak_memory_bytes", 4096),
        ("anon_bytes", 1024),
        ("file_bytes", 2048),
        ("major_faults", 7),
        ("oom_kills", 0),
        ("tasks", 3),
        ("pids_limit_hits", 2),
        ("read_bytes", 23),
        ("write_bytes", 11),
        ("read_ops", 3),
        ("write_ops", 5),
        ("cpu_stall_usec", 100),
    ] {
        assert_eq!(data[name], Some(value), "{name}");
    }
    assert_eq!(data["memory_bytes"], None);
}

#[test]
fn malformed_or_unavailable_counters_stay_blank() {
    assert!(
        Snapshot::default()
            .counters()
            .iter()
            .all(|(_, n)| n.is_none())
    );
    let sample = Snapshot {
        cpu: Some("usage_usec ?".into()),
        io: Some(format!(
            "8:1 rbytes={} wbytes=?\n8:2 rbytes=1 wbytes=4",
            u64::MAX
        )),
        memory_pressure: Some("full total=7".into()),
        ..Default::default()
    };
    let data: std::collections::HashMap<_, _> = sample.counters().into_iter().collect();
    for name in ["cpu_usec", "read_bytes", "write_bytes", "memory_stall_usec"] {
        assert_eq!(data[name], None, "{name}");
    }
}

// This runs only in the sampler subprocess. EOF means the parent disappeared.
pub fn run(id: u64, group: Option<&Path>, interval: Duration) -> Result<()> {
    let fd: OwnedFd = io::stdin().as_fd().try_clone_to_owned()?;
    let mut control = UnixStream::from(fd);
    control.set_read_timeout(Some(interval))?;
    let start = Instant::now();
    let mut output = io::stdout().lock();
    writeln!(
        output,
        "job_id,unix_ms,elapsed_ms,event,{}",
        Snapshot::default().counters().map(|(key, _)| key).join(",")
    )?;
    let mut event = "start";
    loop {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
        let elapsed = start.elapsed().as_millis();
        write!(output, "{id},{now},{elapsed},{event}")?;
        for (_, n) in group.map(Snapshot::read).unwrap_or_default().counters() {
            write!(output, ",")?;
            if let Some(n) = n {
                write!(output, "{n}")?;
            }
        }
        writeln!(output)?;
        output.flush()?;
        if event != "start" && event != "sample" {
            return Ok(());
        }
        let mut byte = [0];
        event = match control.read(&mut byte) {
            Ok(0) => return Ok(()),
            Ok(_) => match byte[0] {
                b'd' => "done",
                b'c' => "cancelled",
                b'l' => "launch_error",
                _ => "failed",
            },
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                "sample"
            }
            Err(e) => return Err(e.into()),
        };
    }
}
