// Diagnostics must never unwind job cleanup, even if the log reader exits.
macro_rules! warn {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr().lock(), $($arg)*);
    }};
}

mod affinity;
mod cgroup;
pub use cgroup::CgroupOptions;
mod devices;
mod history;
mod host;
pub(crate) mod instrumentation;
mod job;
mod job_config;
mod queue;
mod runner;
mod scheduler;
mod server;
mod storage;

use crate::{
    model::{JobStatus, Outcome},
    protocol::{LsResponse, Request, Response, SubmitResponse},
};
use anyhow::Result;
use queue::Queue;
use runner::{Completion, ProcessRunner, Runner};
use server::Server;
use std::collections::HashMap;
use std::{fs, os::unix::fs::DirBuilderExt, path::PathBuf};
use tokio::signal::unix::{SignalKind, signal};
use tokio::{sync::oneshot, task::JoinSet};
#[derive(Debug)]
/// Options for rlurmd daemon
pub struct Config {
    pub(crate) memory: usize,
    pub(crate) cores: usize,
    pub(crate) reserve_cores: usize,
    pub(crate) gpus: usize,
}

type Reply = oneshot::Sender<Response>;

struct Active {
    task_id: tokio::task::Id,
    cancel: Option<oneshot::Sender<()>>,
    replies: Vec<Reply>,
}

impl Active {
    fn stop(&mut self) {
        if let Some(tx) = self.cancel.take() {
            let _ = tx.send(());
        }
    }
}

enum Action {
    Respond(Response),
    Wait(u64),
    Cancel(u64),
}

struct Daemon<R> {
    queue: Queue,
    host: host::Monitor,
    runner: R,
    tasks: JoinSet<(u64, Result<Completion>)>,
    active: HashMap<u64, Active>,
    waiters: Vec<(u64, Reply)>,
}

impl<R: Runner> Daemon<R> {
    fn new(queue: Queue, runner: R) -> Self {
        Self {
            queue,
            host: host::Monitor::default(),
            runner,
            tasks: JoinSet::new(),
            active: HashMap::new(),
            waiters: Vec::new(),
        }
    }

    fn handle(&mut self, request: Request, reply: Reply) {
        let response = match self.dispatch(request) {
            Ok(Action::Wait(id)) => return self.waiters.push((id, reply)),
            Ok(Action::Cancel(id)) => {
                if let Some(active) = self.active.get_mut(&id) {
                    active.stop();
                    active.replies.push(reply);
                    return;
                }
                match self.queue.cancel_queued(id) {
                    Ok(()) => {
                        self.notify(id);
                        Response::Cancel
                    }
                    Err(error) => Response::Error(format!("{error:#}")),
                }
            }
            Ok(Action::Respond(response)) => response,
            Err(error) => Response::Error(format!("{error:#}")),
        };
        let _ = reply.send(response);
    }

    fn dispatch(&mut self, request: Request) -> Result<Action> {
        let response = match request {
            Request::Hold { name, resources } => {
                let id = self.queue.hold(name, resources)?;
                self.schedule()?;
                Response::Hold(self.queue.info(id)?)
            }
            Request::Release(id) => {
                self.queue.release(id)?;
                self.notify(id);
                Response::Updated
            }
            Request::Stage => Response::Stage(self.queue.stage()?),
            Request::Submit(options) => {
                self.queue.submit(options)?;
                Response::Submit(SubmitResponse {})
            }
            Request::Status | Request::Monitor(_) => {
                let mut status = match request {
                    Request::Monitor(revision) => self.queue.snapshot(revision),
                    _ => self.queue.status(),
                };
                status.host = self.host.latest();
                Response::Status(Box::new(status))
            }
            Request::HostHistory => Response::HostHistory(self.host.history()),
            Request::Ls => Response::Ls(LsResponse {
                jobs: self.queue.list(),
            }),
            Request::Priority { id, priority } => {
                self.queue.priority(id, priority)?;
                Response::Updated
            }
            Request::Cancel(opt) => return Ok(Action::Cancel(self.queue.resolve(&opt.id)?)),
            Request::Wait(id) => {
                let job = self.queue.info(id)?;
                anyhow::ensure!(
                    job.status != JobStatus::Staging,
                    "job {id} has not been submitted"
                );
                if job.status == JobStatus::Queued
                    || (!job.manual && job.status == JobStatus::Running)
                {
                    self.waiters.retain(|(_, reply)| !reply.is_closed());
                    anyhow::ensure!(
                        self.waiters.len() < server::max_waiters(),
                        "too many active waits"
                    );
                    return Ok(Action::Wait(id));
                }
                Response::Wait(job)
            }
        };
        Ok(Action::Respond(response))
    }

    fn notify(&mut self, id: u64) {
        if !self.waiters.iter().any(|(waiting, _)| *waiting == id) {
            return;
        }
        let response = self
            .queue
            .info(id)
            .map(Response::Wait)
            .unwrap_or_else(|e| Response::Error(format!("{e:#}")));
        for (_, reply) in self.waiters.extract_if(.., |(waiting, _)| *waiting == id) {
            let _ = reply.send(response.clone());
        }
    }

    fn schedule(&mut self) -> Result<()> {
        while let Some(next) = self.queue.schedule(|slots| self.runner.cuda(slots))? {
            let job = match next {
                job::Scheduled::Granted(id) => {
                    self.notify(id);
                    continue;
                }
                job::Scheduled::Process(job) => job,
            };
            let id = job.id;
            let (tx, rx) = oneshot::channel();
            match self.runner.start(&job, rx) {
                Ok(task) => {
                    let task_id = self.tasks.spawn(async move { (id, task.await) }).id();
                    self.active.insert(
                        id,
                        Active {
                            task_id,
                            cancel: Some(tx),
                            replies: Vec::new(),
                        },
                    );
                }
                Err(error) => {
                    self.queue
                        .finish(id, Outcome::LaunchError(format!("{error:#}")))?;
                    self.notify(id);
                }
            }
        }
        Ok(())
    }

    fn complete(&mut self, id: u64, result: Result<Completion>) -> Result<()> {
        let active = self
            .active
            .remove(&id)
            .expect("completion from active runner");
        let response = match result {
            Err(error) => {
                let message =
                    format!("job {id}: runner failed, resources held until restart: {error:#}");
                warn!("{message}");
                self.queue
                    .finish(id, Outcome::RunnerError(message.clone()))?;
                for blocked in self.queue.blocked() {
                    self.queue.fail_blocked(blocked)?;
                    self.notify(blocked);
                }
                Response::Error(message)
            }
            Ok(Completion::Finished(outcome)) => {
                self.queue.finish(id, outcome)?;
                Response::Error(format!("job {id} has already finished"))
            }
            Ok(Completion::Cancelled) => {
                self.queue.cancelled_by_runner(id)?;
                Response::Cancel
            }
        };
        self.notify(id);
        for reply in active.replies {
            let _ = reply.send(response.clone());
        }
        Ok(())
    }

    fn joined(
        &mut self,
        result: std::result::Result<(u64, Result<Completion>), tokio::task::JoinError>,
    ) -> Result<()> {
        match result {
            Ok((id, status)) => self.complete(id, status),
            Err(error) => {
                let Some((&id, _)) = self.active.iter().find(|(_, a)| a.task_id == error.id())
                else {
                    return Err(error.into());
                };
                self.complete(id, Err(error.into()))
            }
        }
    }

    async fn shutdown(&mut self) -> Result<()> {
        for active in self.active.values_mut() {
            active.stop();
        }
        let mut result = Ok(());
        // Drain every runner even if another runner or record write fails.
        while let Some(joined) = self.tasks.join_next().await {
            result = result.and(self.joined(joined));
        }
        result
    }

    async fn serve(&mut self, server: &mut Server) -> Result<()> {
        let mut terminate = signal(SignalKind::terminate())?;
        let mut interrupt = signal(SignalKind::interrupt())?;
        let (tx, mut requests) = tokio::sync::mpsc::channel(server::max_clients());
        let listener = server.serve(tx);
        tokio::pin!(listener);
        loop {
            self.schedule()?;
            tokio::select! {
                result = &mut listener => return result,
                _ = terminate.recv() => return Ok(()),
                _ = interrupt.recv() => return Ok(()),
                Some((request, reply)) = requests.recv() => self.handle(request, reply),
                Some(joined) = self.tasks.join_next(), if !self.tasks.is_empty() => {
                    self.joined(joined)?;
                }
            }
        }
    }
}

#[tokio::main(flavor = "current_thread")]
pub async fn run(
    mut config: Config,
    dir: Option<PathBuf>,
    groups: CgroupOptions,
    sample_ms: u64,
) -> Result<()> {
    let root = crate::paths::runtime_dir()?;
    let mut server = Server::bind()?;
    let data = dir
        .or_else(|| std::env::var_os("STATE_DIRECTORY").map(PathBuf::from))
        .unwrap_or(root);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&data)?;
    let affinity = affinity::Affinity::reserve(config.reserve_cores, &mut config.cores)?;
    let devices = devices::Devices::discover(config.gpus).await?;
    let gpu_mask = devices.select(&(0..config.gpus).collect::<Vec<_>>());
    let mut daemon = Daemon::new(
        Queue::new(data.canonicalize()?, config)?,
        ProcessRunner {
            devices,
            groups: groups.setup()?,
            affinity,
            sample_ms,
        },
    );
    if cfg!(target_os = "linux") {
        daemon.host.start(&data, &gpu_mask);
    }
    let result = daemon.serve(&mut server).await;
    let shutdown = daemon.shutdown().await;
    for (_, reply) in daemon.waiters.drain(..) {
        let _ = reply.send(Response::Error(
            "daemon stopped while job was queued".into(),
        ));
    }
    server.drain().await;
    result.and(shutdown)
}

#[cfg(test)]
mod tests;
