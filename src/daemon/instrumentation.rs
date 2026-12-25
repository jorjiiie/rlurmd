//! Optional observers. The runner alone owns the workload and its cgroup.
mod gpu;
mod resources;

use anyhow::{Context, Result};
use std::{
    fs::{self, File},
    io::Write,
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::Path,
    process::Stdio,
    time::Duration,
};
use tokio::{
    process::{Child, Command},
    time::timeout,
};

pub(crate) fn worker() -> Result<()> {
    let mut args = std::env::args_os().skip(2);
    let id = args
        .next()
        .context("missing job id")?
        .into_string()
        .ok()
        .context("invalid id")?
        .parse()?;
    let group = args.next();
    resources::run(id, group.as_deref().map(Path::new))
}

struct Sampler {
    control: UnixStream,
    child: Child,
}

impl Sampler {
    fn start(id: u64, dir: &Path, group: Option<&Path>) -> Result<Self> {
        let (control, input) = UnixStream::pair()?;
        control.set_nonblocking(true)?;
        let child = Command::new(std::env::current_exe()?)
            .arg("__sample")
            .arg(id.to_string())
            .args(group)
            .stdin(Stdio::from(OwnedFd::from(input)))
            .stdout(File::create_new(dir.join("metrics.csv"))?)
            .kill_on_drop(true)
            .spawn()?;
        Ok(Self { control, child })
    }
    async fn finish(mut self, event: u8) {
        if let Err(e) = self.control.write_all(&[event]) {
            eprintln!("sampler disconnected: {e}");
        }
        if !matches!(timeout(Duration::from_secs(2),self.child.wait()).await,Ok(Ok(status)) if status.success())
        {
            eprintln!("sampler did not finish cleanly");
        }
    }
}

pub struct Instrumentation {
    sampler: Option<Sampler>,
    gpu: Option<gpu::Gpu>,
}

impl Instrumentation {
    pub fn start(id: u64, dir: &Path, group: Option<&Path>, devices: &str) -> Self {
        let output = dir.join(".rlurmd");
        if let Err(e) = fs::create_dir_all(&output) {
            eprintln!("job {id}: no metrics directory: {e}");
            return Self {
                sampler: None,
                gpu: None,
            };
        }
        let sampler = Sampler::start(id, &output, group)
            .map_err(|e| eprintln!("job {id}: sampler: {e:#}"))
            .ok();
        let gpu = if !devices.starts_with("GPU-") {
            None
        } else {
            gpu::Gpu::start(&output.join("gpu.csv"), devices)
                .map_err(|e| eprintln!("job {id}: GPU metrics: {e:#}"))
                .ok()
        };
        Self { sampler, gpu }
    }

    pub async fn finish(self, event: u8) {
        let cpu = async {
            if let Some(sampler) = self.sampler {
                sampler.finish(event).await;
            }
        };
        let gpu = async {
            if let Some(gpu) = self.gpu {
                let _ = timeout(Duration::from_secs(2), gpu.stop()).await;
            }
        };
        tokio::join!(cpu, gpu);
    }
}
