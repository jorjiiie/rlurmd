use super::history::History;
use super::job_config::MAX_JOB_CONFIG_BYTES;
use crate::model::{JobStatus, JobView};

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

    pub fn jobs_dir(&self) -> PathBuf {
        self.0.join("jobs")
    }
    pub fn dir(&self, id: u64) -> PathBuf {
        self.jobs_dir().join(id.to_string())
    }
    fn record(&self, id: u64) -> PathBuf {
        self.0.join("records").join(format!("{id}.json"))
    }

    pub fn has_record(&self, id: u64) -> bool {
        self.record(id).exists()
    }

    pub fn stage(&self, id: u64) -> Result<PathBuf> {
        let dir = self.dir(id);
        fs::create_dir(&dir).context("creating job directory")?;
        Ok(dir)
    }

    pub fn load_history(&self) -> History {
        let mut history = History::new();
        let entries = match fs::read_dir(self.0.join("records")) {
            Ok(entries) => entries,
            Err(e) => {
                warn!("cannot read job history: {e}");
                return history;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(e) => e,
                Err(e) => {
                    warn!("cannot read record directory entry: {e}");
                    continue;
                }
            };
            let name = entry.file_name();
            let Some(id) = name
                .to_str()
                .and_then(|s| s.strip_suffix(".json"))
                .and_then(|s| s.parse::<u64>().ok())
            else {
                continue;
            };
            if name != std::ffi::OsStr::new(&format!("{id}.json")) {
                continue;
            }
            match self.read_record(id) {
                Ok((view, mtime)) => history.restore(view, mtime),
                Err(e) => warn!("job {id}: skipping invalid history record: {e:#}"),
            }
        }
        history
    }

    fn read_record(&self, id: u64) -> Result<(JobView, u128)> {
        let mut bytes = Vec::new();
        const LIMIT: u64 = 1024 * 1024;
        let file = regular(&self.record(id)).context("job not found")?;
        let mtime = file
            .metadata()?
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        file.take(LIMIT + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= LIMIT, "oversized job record");
        let view: JobView = serde_json::from_slice(&bytes)?;
        ensure!(
            view.info.id == id && (1..(1 << 53)).contains(&id) && !view.info.manual,
            "invalid job identity"
        );
        Ok((view, mtime))
    }

    pub fn previous(&self, id: u64) -> Result<PathBuf> {
        let info = self.read_record(id)?.0.info;
        ensure!(
            matches!(info.status, JobStatus::Staging | JobStatus::Queued),
            "job {id} is not staged"
        );
        Ok(self.dir(id))
    }

    // Records are best-effort snapshots. A failed write must never suppress
    // a completion notification or stop another running experiment.
    pub fn record_status(&self, view: &JobView) {
        if view.info.manual {
            return;
        }
        if let Err(error) = self.write(view) {
            warn!("job {}: cannot save record: {error:#}", view.info.id);
        }
    }
    fn write(&self, view: &JobView) -> Result<()> {
        let path = self.record(view.info.id);
        let tmp = path.with_extension(format!("{:016x}.tmp", fastrand::u64(..)));
        let mut file = fs::File::create_new(&tmp)?;
        let result = file
            .write_all(&serde_json::to_vec_pretty(view)?)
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
