use super::cgroup;
use super::instrumentation::Instrumentation;
use super::job::Launch;
use crate::model::Outcome;
use anyhow::{Context, Result};
use std::fs::File;
use std::os::unix::process::CommandExt;
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};
use tokio::{
    process::Child,
    sync::oneshot,
    time::{self, Duration},
};

pub enum Completion {
    Finished(Outcome),
    Cancelled,
}

pub trait Runner {
    fn cuda(&self, slots: &[usize]) -> String;
    fn start(
        &mut self,
        job: &Launch,
        cancel: oneshot::Receiver<()>,
    ) -> Result<impl Future<Output = Result<Completion>> + Send + 'static>;
}

pub struct ProcessRunner {
    pub(super) devices: super::devices::Devices,
    pub(super) groups: cgroup::Groups,
    pub(super) sample_ms: u64,
    pub(super) affinity: super::affinity::Affinity,
}

impl Runner for ProcessRunner {
    fn cuda(&self, slots: &[usize]) -> String {
        self.devices.select(slots)
    }
    fn start(
        &mut self,
        job: &Launch,
        cancel: oneshot::Receiver<()>,
    ) -> Result<impl Future<Output = Result<Completion>> + Send + 'static> {
        let devices = self.cuda(&job.devices);
        let result = Task::start(job, &devices, self);
        let id = job.id;
        let sample_ms = self.sample_ms;
        let dir = job.dir.clone();
        Ok(async move {
            match result {
                Ok(task) => task.run(cancel).await,
                Err(e) => {
                    Instrumentation::start(id, &dir, None, "", sample_ms)
                        .finish(b'l')
                        .await;
                    Ok(Completion::Finished(Outcome::LaunchError(format!("{e:#}"))))
                }
            }
        })
    }
}

struct Task {
    child: Child,
    pgid: i32,
    metrics: Instrumentation,
    group: Option<cgroup::Group>,
}

impl Task {
    fn start(job: &Launch, devices: &str, runner: &ProcessRunner) -> Result<Self> {
        let dir = &job.dir;
        let python = &job.python;
        super::storage::check_entrypoint(dir)?;
        let mut command = Command::new(python);
        command
            .args(["-u", "main.py"])
            .current_dir(dir)
            .process_group(0)
            .env("CUDA_VISIBLE_DEVICES", devices)
            .stdin(Stdio::null())
            .stdout(File::create_new(dir.join("log.out")).context("opening log.out")?)
            .stderr(File::create_new(dir.join("log.err")).context("opening log.err")?);
        runner.affinity.apply(&mut command);
        let pending = runner.groups.prepare(job, &mut command)?;
        let child = tokio::process::Command::from(command)
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("launching {python}"))?;
        let group = pending.and_then(cgroup::Pending::confirm);
        let metrics = Instrumentation::start(
            job.id,
            dir,
            group.as_ref().map(cgroup::Group::path),
            devices,
            runner.sample_ms,
        );
        Ok(Self {
            pgid: child.id().expect("new child has PID") as i32,
            child,
            group,
            metrics,
        })
    }

    fn stop_group(&self) -> Result<()> {
        // The child leads a dedicated process group, including ordinary workers.
        if unsafe { libc::killpg(self.pgid, libc::SIGKILL) } != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error.into());
            }
        }
        Ok(())
    }

    async fn drain(&self) -> Result<()> {
        if let Some(group) = &self.group {
            group.drain().await?;
        } else {
            // Without a cgroup, wait for ordinary descendants to leave the group.
            loop {
                if unsafe { libc::killpg(self.pgid, 0) } != 0 {
                    let error = std::io::Error::last_os_error();
                    if error.raw_os_error() == Some(libc::ESRCH) {
                        break;
                    }
                    return Err(error.into());
                }
                time::sleep(Duration::from_millis(25)).await;
            }
        }
        Ok(())
    }

    async fn run(mut self, mut cancel: oneshot::Receiver<()>) -> Result<Completion> {
        let exit = tokio::select! {
            biased;
            status = self.child.wait() => Some(status),
            _ = &mut cancel => None,
        };
        // Attempt all cleanup even if one step fails. Unknown ownership is
        // reported to the daemon so the reservation stays quarantined.
        let stopped = self.stop_group();
        let reaped = async {
            if exit.is_none() {
                self.child.wait().await?;
            }
            Ok::<_, std::io::Error>(())
        };
        let reaped = time::timeout(Duration::from_secs(5), reaped).await;
        let drained = time::timeout(Duration::from_secs(5), self.drain()).await;
        let result = (|| -> Result<Completion> {
            stopped?;
            reaped.context("timed out reaping job")??;
            drained.context("timed out draining workers")??;
            let Some(status) = exit else {
                return Ok(Completion::Cancelled);
            };
            let status = status?;
            let outcome = match status.code() {
                Some(code) => Outcome::Exit(code),
                None => Outcome::Signal(status.signal().context("missing exit signal")?),
            };
            Ok(Completion::Finished(outcome))
        })();
        let event = match &result {
            Ok(Completion::Cancelled) => b'c',
            Ok(Completion::Finished(Outcome::Exit(0))) => b'd',
            _ => b'f',
        };
        self.metrics.finish(event).await;
        result
    }
}
