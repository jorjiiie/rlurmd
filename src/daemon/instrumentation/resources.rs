use anyhow::Result;
use std::{
    fs,
    io::{self, Read, Write},
    os::fd::{AsFd, OwnedFd},
    os::unix::net::UnixStream,
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
pub(super) const COUNTERS: [&str; 6] = [
    "cpu_usec",
    "memory_bytes",
    "peak_memory_bytes",
    "oom_kills",
    "read_bytes",
    "write_bytes",
];

fn counters(dir: &Path) -> [Option<u64>; COUNTERS.len()] {
    let read = |name: &str| fs::read_to_string(dir.join(name)).ok();
    let number = |name: &str| read(name)?.trim().parse::<u64>().ok();
    let field = |name: &str, key: &str| {
        read(name)?.lines().find_map(|line| {
            let (k, v) = line.split_once(' ')?;
            if k == key {
                v.parse::<u64>().ok()
            } else {
                None
            }
        })
    };
    let io = read("io.stat");
    let total = |prefix: &str| {
        io.as_ref().map(|data| {
            data.split_whitespace()
                .filter_map(|s| s.strip_prefix(prefix)?.parse::<u64>().ok())
                .sum::<u64>()
        })
    };
    [
        field("cpu.stat", "usage_usec"),
        number("memory.current"),
        number("memory.peak"),
        field("memory.events", "oom_kill"),
        total("rbytes="),
        total("wbytes="),
    ]
}
#[test]
fn counters_are_optional_and_sum_devices() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    fs::write(path.join("cpu.stat"), "usage_usec 70\nsystem_usec 5").unwrap();
    fs::write(
        path.join("io.stat"),
        "8:1 rbytes=20 wbytes=4\n8:2 wbytes=7 rbytes=3",
    )
    .unwrap();
    fs::write(path.join("memory.peak"), "512\n").unwrap();
    fs::write(path.join("memory.events"), "oom_kill 0").unwrap();
    let data = counters(path);
    assert_eq!(
        data,
        [Some(70), None, Some(512), Some(0), Some(23), Some(11)]
    );
}

// This runs only in the sampler subprocess. EOF means the parent disappeared.
pub fn run(id: u64, group: Option<&Path>) -> Result<()> {
    let fd: OwnedFd = io::stdin().as_fd().try_clone_to_owned()?;
    let mut control = UnixStream::from(fd);
    control.set_read_timeout(Some(Duration::from_secs(1)))?;
    let start = Instant::now();
    let mut output = io::stdout().lock();
    writeln!(
        output,
        "job_id,unix_ms,elapsed_ms,event,{}",
        COUNTERS.join(",")
    )?;
    let mut event = "start";
    loop {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
        let elapsed = start.elapsed().as_millis();
        write!(output, "{id},{now},{elapsed},{event}")?;
        for n in group.map(counters).unwrap_or_default() {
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
