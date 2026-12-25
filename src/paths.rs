use anyhow::Context;
use std::path::PathBuf;
// Clients locate the per-user socket independently of the job filesystem.
pub fn runtime_dir() -> anyhow::Result<PathBuf> {
    Ok(PathBuf::from(std::env::var_os("HOME").context("missing HOME")?).join(".rlurmd"))
}

pub fn socket() -> anyhow::Result<PathBuf> {
    Ok(runtime_dir()?.join("daemon.sock"))
}
