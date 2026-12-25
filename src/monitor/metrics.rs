//! Only read bounded tails of scheduler-generated CSVs. The URL supplies
//! a session job ID, never a filename or a directory.
use rustix::fs::{Mode, OFlags, open, openat};
use serde::Serialize;
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::Path,
};

const LIMIT: u64 = 512 * 1024;

#[derive(Serialize)]
pub(super) struct Metrics {
    truncated: bool,
    skipped: usize,
    sampled: bool,
    samples: Vec<Sample>,
    gpu: Vec<GpuSample>,
}

#[derive(Default, Serialize)]
struct Sample {
    unix_ms: u64,
    elapsed_ms: u64,
    event: String,
    cpu_usec: Option<u64>,
    memory_bytes: Option<u64>,
    peak_memory_bytes: Option<u64>,
    oom_kills: Option<u64>,
    read_bytes: Option<u64>,
    write_bytes: Option<u64>,
    tasks: Option<u64>,
    cpu_stall_usec: Option<u64>,
    memory_stall_usec: Option<u64>,
    io_stall_usec: Option<u64>,
}

#[derive(Serialize)]
struct GpuSample {
    timestamp: String,
    index: u32,
    utilization: Option<u32>,
    memory_mib: Option<u64>,
    watts: Option<f64>,
}

// Send enough points for the display while keeping the first and last
// samples, including any terminal event, in a bounded response.
fn thin<T>(rows: &mut Vec<T>) -> bool {
    const POINTS: usize = 480;
    let len = rows.len();
    if len <= POINTS {
        return false;
    }
    let (mut pos, mut kept) = (0, 0);
    rows.retain(|_| {
        let keep = pos == kept * (len - 1) / (POINTS - 1);
        pos += 1;
        kept += usize::from(keep);
        keep
    });
    true
}

#[derive(Default)]
struct Tail {
    header: String,
    data: String,
    truncated: bool,
}

fn tail(dir: &impl std::os::fd::AsFd, name: &str) -> io::Result<Tail> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let mut file = File::from(openat(dir, name, flags, Mode::empty())?);
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut header = String::new();
    BufReader::new((&mut file).take(4096)).read_line(&mut header)?;
    if !header.ends_with('\n') {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let start = meta.len().saturating_sub(LIMIT).max(header.len() as u64);
    let truncated = start > header.len() as u64;
    file.seek(SeekFrom::Start(start))?;
    let mut data = String::new();
    file.take(meta.len().saturating_sub(start))
        .read_to_string(&mut data)?;
    data.truncate(data.rfind('\n').map_or(0, |i| i + 1));
    if truncated {
        data.drain(..data.find('\n').map_or(0, |i| i + 1));
    }
    Ok(Tail {
        header,
        data,
        truncated,
    })
}

// Select by header so missing or reordered counters never shift a chart.
fn sample(line: &str, id: u64, columns: &[&str]) -> Option<Sample> {
    let mut fields = line.split(',');
    if fields.next()?.parse::<u64>().ok()? != id {
        return None;
    }
    let unix_ms = fields.next()?.parse().ok()?;
    let elapsed_ms = fields.next()?.parse().ok()?;
    let event = fields.next()?;
    if !matches!(
        event,
        "start" | "sample" | "done" | "failed" | "cancelled" | "launch_error"
    ) {
        return None;
    }
    let mut point = Sample {
        unix_ms,
        elapsed_ms,
        event: event.into(),
        ..Default::default()
    };
    for key in columns {
        let raw = fields.next()?;
        let value = if raw.is_empty() {
            None
        } else {
            Some(raw.parse().ok()?)
        };
        match *key {
            "cpu_usec" => point.cpu_usec = value,
            "memory_bytes" => point.memory_bytes = value,
            "peak_memory_bytes" => point.peak_memory_bytes = value,
            "oom_kills" => point.oom_kills = value,
            "read_bytes" => point.read_bytes = value,
            "write_bytes" => point.write_bytes = value,
            "tasks" => point.tasks = value,
            "cpu_stall_usec" => point.cpu_stall_usec = value,
            "memory_stall_usec" => point.memory_stall_usec = value,
            "io_stall_usec" => point.io_stall_usec = value,
            _ => {}
        }
    }
    fields.next().is_none().then_some(point)
}

fn gpu_sample(line: &str) -> Option<GpuSample> {
    let mut fields = line.split(',').map(str::trim);
    let stamp = fields.next()?;
    if stamp.len() > 32
        || !stamp
            .bytes()
            .all(|b| b.is_ascii_digit() || b"/: .-".contains(&b))
    {
        return None;
    }
    let index = fields.next()?.parse().ok()?;
    fields.next()?; // UUID
    Some(GpuSample {
        timestamp: stamp.into(),
        index,
        utilization: fields.next()?.parse().ok(),
        memory_mib: fields.next()?.parse().ok(),
        watts: fields.next()?.parse::<f64>().ok().filter(|n| n.is_finite()),
    })
}

pub(super) fn read(root: &Path, id: u64, gpu_job: bool) -> io::Result<Metrics> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let root = open(root, flags, Mode::empty())?;
    let job = openat(root, id.to_string(), flags, Mode::empty())?;
    let dir = openat(job, ".rlurmd", flags, Mode::empty())?;
    let resources = tail(&dir, "metrics.csv");
    let devices = gpu_job.then(|| tail(&dir, "gpu.csv").ok()).flatten();
    if resources.is_err() && devices.is_none() {
        return Err(io::ErrorKind::NotFound.into());
    }
    let resources = resources.unwrap_or_default();
    let columns: Vec<_> = resources.header.trim_end().split(',').collect();
    if !resources.data.is_empty()
        && !columns.starts_with(&["job_id", "unix_ms", "elapsed_ms", "event"])
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut skipped = 0;
    let mut samples = Vec::new();
    for row in resources.data.lines() {
        match sample(row, id, &columns[4..]) {
            Some(point) => samples.push(point),
            None => skipped += 1,
        }
    }
    let devices = devices.unwrap_or_default();
    let mut groups = std::collections::BTreeMap::<u32, Vec<GpuSample>>::new();
    for point in devices
        .data
        .lines()
        .filter(|s| !s.starts_with("timestamp,"))
        .filter_map(|row| {
            let point = gpu_sample(row);
            if point.is_none() {
                skipped += 1;
            }
            point
        })
    {
        groups.entry(point.index).or_default().push(point);
    }
    let mut sampled = thin(&mut samples);
    let mut gpu = Vec::new();
    for mut points in groups.into_values() {
        sampled |= thin(&mut points);
        gpu.extend(points);
    }
    Ok(Metrics {
        sampled,
        truncated: resources.truncated || devices.truncated,
        skipped,
        samples,
        gpu,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn decimation_keeps_endpoints_and_order() {
        for n in [1, 479, 480, 481, 2500, 10001] {
            let mut data: Vec<usize> = (0..n).collect();
            assert_eq!(thin(&mut data), n > 480);
            assert_eq!(data.len(), n.min(480));
            assert_eq!(data[0], 0);
            assert_eq!(data.last(), Some(&(n - 1)));
            assert!(data.windows(2).all(|w| w[1] > w[0]));
        }
    }

    #[test]
    fn bounded_complete_rows_and_no_symlinks() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let dir = root.join("1/.rlurmd");
        fs::create_dir_all(&dir)?;
        let row = "1,3000,2000,sample,,123\n";
        let path = dir.join("metrics.csv");
        fs::write(
            &path,
            format!(
                "job_id,unix_ms,elapsed_ms,event,tasks,cpu_usec\n{}\n{row}{}partial",
                "x".repeat(LIMIT as usize),
                row.replacen("1,", "2,", 1)
            ),
        )?;
        fs::write(
            dir.join("gpu.csv"),
            "timestamp, index, uuid, utilization.gpu, memory.used, power.draw\n2026/12/24 09:31:13.104, 2, GPU-test, 74, 1234, [N/A]\n",
        )?;
        let result = read(root, 1, true)?;
        assert!(result.truncated);
        assert_eq!(result.skipped, 1);
        assert_eq!(result.samples.len(), 1);
        assert_eq!(result.samples[0].cpu_usec, Some(123));
        assert_eq!(result.gpu[0].utilization, Some(74));
        assert_eq!(result.gpu[0].watts, None);
        fs::rename(&path, dir.join("other"))?;
        symlink("other", path)?;
        assert!(read(root, 1, false).is_err());
        symlink(root.join("1"), root.join("2"))?;
        assert!(read(root, 2, true).is_err());
        Ok(())
    }
}
