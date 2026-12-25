use super::job_config::MAX_JOB_CONFIG_BYTES;
use crate::model::{JobInfo, JobStatus};

use anyhow::{Context, Result, ensure};
use std::{fs, io::Write, path::PathBuf};
use std::{
    io::{ErrorKind, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

pub(super) struct Storage(PathBuf);

impl Storage {
    pub fn new(root: PathBuf) -> Result<Self> {
        fs::create_dir_all(root.join("jobs"))?;
        fs::create_dir_all(root.join("records"))?;
        Ok(Self(root))
    }

    fn dir(&self, id: u64) -> PathBuf {
        self.0.join("jobs").join(id.to_string())
    }
    fn record(&self, id: u64) -> PathBuf {
        self.0.join("records").join(format!("{id}.json"))
    }

    pub fn stage(&self) -> Result<(u64, PathBuf)> {
        let id = fastrand::u64(1..(1 << 53));
        let dir = self.dir(id);
        fs::create_dir(&dir).context("creating job directory")?;
        Ok((id, dir))
    }

    pub fn previous(&self, id: u64) -> Result<PathBuf> {
        let mut bytes = Vec::new();
        const LIMIT: u64 = 1024 * 1024;
        regular(&self.record(id))
            .context("job not found")?
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= LIMIT, "oversized job record");
        let info: JobInfo = serde_json::from_slice(&bytes)?;
        ensure!(
            info.id == id && matches!(info.status, JobStatus::Staging | JobStatus::Queued),
            "job {id} is not staged"
        );
        Ok(self.dir(id))
    }

    // Records are best-effort snapshots. A failed write must never suppress
    // a completion notification or stop another running experiment.
    pub fn record_status(&self, info: &JobInfo) {
        if let Err(error) = self.write(info) {
            eprintln!("job {}: cannot save record: {error:#}", info.id);
        }
    }
    fn write(&self, info: &JobInfo) -> Result<()> {
        let path = self.record(info.id);
        let tmp = path.with_extension(format!("{:016x}.tmp", fastrand::u64(..)));
        let mut file = fs::File::create_new(&tmp)?;
        let result = file
            .write_all(&serde_json::to_vec_pretty(info)?)
            .and_then(|()| fs::rename(&tmp, path));
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        Ok(result?)
    }
}
fn regular(path: &Path) -> Result<fs::File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    ensure!(
        file.metadata()?.is_file(),
        "{} must be a regular file",
        path.display()
    );
    Ok(file)
}

fn required_job_file(dir: &Path, name: &str) -> Result<fs::File> {
    regular(&dir.join(name)).map_err(|e| {
        if e.downcast_ref::<std::io::Error>()
            .is_some_and(|err| err.kind() == ErrorKind::NotFound)
        {
            anyhow::anyhow!("{name} not found in {}", dir.display())
        } else {
            e
        }
    })
}

pub fn check_entrypoint(dir: &Path) -> Result<()> {
    required_job_file(dir, "main.py")?;
    Ok(())
}

pub(super) fn job_inputs(dir: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    required_job_file(dir, "job.toml")?
        .take((MAX_JOB_CONFIG_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    required_job_file(dir, "main.py")?;
    Ok(bytes)
}
