use anyhow::{Context, Result};
use std::{fs::File, path::Path, process::Stdio};
use tokio::process::{Child, Command};

pub(super) struct Gpu {
    child: Child,
}

impl Gpu {
    pub fn start(path: &Path, devices: &str) -> Result<Self> {
        let output = File::create_new(path)?;
        let child = Command::new("nvidia-smi")
            .kill_on_drop(true)
            .args([
                "-i",
                devices,
                "--query-gpu=timestamp,index,uuid,utilization.gpu,memory.used,power.draw",
                "--format=csv,nounits",
                "--loop-ms",
                "1000",
            ])
            .stdin(Stdio::null())
            .stdout(output)
            .stderr(File::create_new(path.with_extension("err"))?)
            .spawn()
            .context("starting nvidia-smi")?;
        Ok(Self { child })
    }
    pub async fn stop(mut self) {
        if let Err(error) = self.child.kill().await {
            eprintln!("GPU helper cleanup: {error}");
        }
    }
}
