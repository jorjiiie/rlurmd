use super::*;
use crate::protocol::CancelJobOptions;
use crate::protocol::{JobRef, SubmitJobOptions};
use job::Launch;

#[derive(Default)]
struct FakeRunner {
    launches: Vec<(u64, Vec<usize>)>,
    exits: HashMap<u64, oneshot::Sender<i32>>,
    fail_next: bool,
}

impl Runner for FakeRunner {
    fn cuda(&self, slots: &[usize]) -> String {
        format!("{slots:?}")
    }
    fn start(
        &mut self,
        job: &Launch,
        cancel: oneshot::Receiver<()>,
    ) -> Result<impl Future<Output = Result<Completion>> + Send + 'static> {
        if std::mem::take(&mut self.fail_next) {
            anyhow::bail!("simulated launch failure")
        }
        self.launches.push((job.id, job.devices.clone()));
        let (tx, rx) = oneshot::channel();
        self.exits.insert(job.id, tx);
        Ok(async move {
            tokio::select! {
                _ = cancel => Ok(Completion::Cancelled),
                code = rx => Ok(Completion::Finished(Outcome::Exit(code?))),
            }
        })
    }
}

fn enqueue(
    daemon: &mut Daemon<FakeRunner>,
    cpus: usize,
    memory: usize,
    gpus: usize,
    priority: i32,
) -> Result<u64> {
    let job = daemon.queue.stage()?;
    fs::write(
        job.dir.join("job.toml"),
        format!(
            "[resources]\ncpus={cpus}\nmem_gb={memory}\ngpus={gpus}\n[job]\nname='fake'\npriority={priority}"
        ),
    )?;
    fs::write(job.dir.join("main.py"), "")?;
    daemon.queue.submit(SubmitJobOptions {
        id: job.id,
        cpus: None,
        mem_gb: None,
    })?;
    Ok(job.id)
}

async fn reap(daemon: &mut Daemon<FakeRunner>) -> Result<()> {
    let (id, status) = daemon.tasks.join_next().await.unwrap()?;
    daemon.complete(id, status)?;
    daemon.schedule()
}

#[tokio::test]
async fn concurrent_jobs_hold_devices_until_cleanup() -> Result<()> {
    let root = tempfile::tempdir()?;
    let queue = Queue::new(
        root.path().into(),
        Config {
            reserve_cores: 0,
            cores: 8,
            memory: 16,
            gpus: 2,
        },
    )?;
    let mut daemon = Daemon::new(queue, FakeRunner::default());
    let a = enqueue(&mut daemon, 1, 1, 1, 0)?;
    let b = enqueue(&mut daemon, 1, 1, 1, 0)?;
    let c = enqueue(&mut daemon, 1, 1, 1, 0)?;
    let cpu = enqueue(&mut daemon, 1, 1, 0, -1)?;
    daemon.schedule()?;
    assert_eq!(
        daemon.runner.launches,
        [(a, vec![0]), (b, vec![1]), (cpu, vec![])]
    );
    let (tx, mut ack) = oneshot::channel();
    daemon.handle(Request::Cancel(CancelJobOptions { id: JobRef::Id(a) }), tx);
    daemon.schedule()?;
    assert!(!daemon.active.contains_key(&c));
    assert!(ack.try_recv().is_err());
    reap(&mut daemon).await?;
    assert!(matches!(ack.await?, Response::Cancel));
    assert_eq!(daemon.runner.launches.last(), Some(&(c, vec![0])));
    assert!(daemon.active.contains_key(&b));
    daemon.shutdown().await?;
    assert!(daemon.active.is_empty());
    Ok(())
}

#[tokio::test]
async fn capacity_priority_and_failed_launch() -> Result<()> {
    let root = tempfile::tempdir()?;
    let queue = Queue::new(
        root.path().into(),
        Config {
            reserve_cores: 0,
            cores: 4,
            memory: 8,
            gpus: 2,
        },
    )?;
    let mut daemon = Daemon::new(queue, FakeRunner::default());
    let cpu = enqueue(&mut daemon, 3, 1, 0, 1)?;
    let mem = enqueue(&mut daemon, 1, 6, 0, 2)?;
    let first = enqueue(&mut daemon, 2, 4, 2, 3)?;
    let failed = enqueue(&mut daemon, 4, 8, 2, 4)?;
    daemon.runner.fail_next = true;
    daemon.schedule()?;
    assert_eq!(daemon.runner.launches, [(first, vec![0, 1])]);
    let info = daemon.queue.info(failed)?;
    assert!(matches!(info.outcome, Some(Outcome::LaunchError(_))));
    daemon.runner.exits.remove(&first).unwrap().send(0).unwrap();
    reap(&mut daemon).await?;
    assert_eq!(&daemon.runner.launches[1..], [(mem, vec![]), (cpu, vec![])]);
    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn lost_runner_notifies_waiters_and_keeps_uncertain_reservations() -> Result<()> {
    let root = tempfile::tempdir()?;
    let queue = Queue::new(
        root.path().into(),
        Config {
            reserve_cores: 0,
            cores: 3,
            memory: 8,
            gpus: 1,
        },
    )?;
    let mut daemon = Daemon::new(queue, FakeRunner::default());
    let failed = enqueue(&mut daemon, 1, 1, 1, 0)?;
    let peer = enqueue(&mut daemon, 1, 1, 0, 0)?;
    let next = enqueue(&mut daemon, 1, 1, 1, 0)?;
    daemon.schedule()?;
    let (tx, rx) = oneshot::channel();
    daemon.handle(Request::Wait(failed), tx);
    let (tx, mut blocked) = oneshot::channel();
    daemon.handle(Request::Wait(next), tx);
    drop(daemon.runner.exits.remove(&failed));
    reap(&mut daemon).await?;
    let Response::Wait(job) = rx.await? else {
        panic!()
    };
    assert!(matches!(job.outcome, Some(Outcome::RunnerError(_))));
    let snapshot = daemon.queue.status();
    assert_eq!(snapshot.reserved.cpus, 2);
    assert_eq!(snapshot.quarantined.cpus, 1);
    assert_eq!(snapshot.quarantined.gpus, 1);
    let held = snapshot.jobs.iter().find(|j| j.info.id == failed).unwrap();
    assert!(held.quarantined);
    assert_eq!(held.gpu_slots, vec![0]);
    assert!(held.timing.finished_ms.is_some());
    assert!(daemon.active.contains_key(&peer));
    assert!(!daemon.active.contains_key(&next));
    let Response::Wait(job) = blocked.try_recv()? else {
        panic!()
    };
    assert_eq!(job.outcome, Some(Outcome::CapacityLost));
    assert!(enqueue(&mut daemon, 1, 1, 1, 0).is_err());
    assert!(enqueue(&mut daemon, 1, 1, 0, 0).is_ok());
    daemon.shutdown().await
}

#[tokio::test]
async fn record_failure_cannot_strand_queued_waiter() -> Result<()> {
    let root = tempfile::tempdir()?;
    let queue = Queue::new(
        root.path().into(),
        Config {
            reserve_cores: 0,
            cores: 1,
            memory: 1,
            gpus: 0,
        },
    )?;
    let mut daemon = Daemon::new(queue, FakeRunner::default());
    let id = enqueue(&mut daemon, 1, 1, 0, 0)?;
    fs::rename(root.path().join("records"), root.path().join("offline"))?;
    let (tx, mut rx) = oneshot::channel();
    daemon.handle(Request::Wait(id), tx);
    let (tx, ack) = oneshot::channel();
    daemon.handle(Request::Cancel(CancelJobOptions { id: JobRef::Id(id) }), tx);
    assert!(matches!(ack.await?, Response::Cancel));
    let Response::Wait(job) = rx.try_recv()? else {
        panic!()
    };
    assert_eq!(job.status, JobStatus::Cancelled);
    Ok(())
}

#[test]
fn disconnected_waiters_release_slots() -> Result<()> {
    let root = tempfile::tempdir()?;
    let queue = Queue::new(
        root.path().into(),
        Config {
            reserve_cores: 0,
            cores: 1,
            memory: 1,
            gpus: 0,
        },
    )?;
    let mut daemon = Daemon::new(queue, FakeRunner::default());
    let id = enqueue(&mut daemon, 1, 1, 0, 0)?;
    let subscribe = |daemon: &mut Daemon<FakeRunner>| {
        let (tx, rx) = oneshot::channel();
        daemon.handle(Request::Wait(id), tx);
        rx
    };
    let mut listeners: Vec<_> = (0..server::max_waiters())
        .map(|_| subscribe(&mut daemon))
        .collect();
    assert!(matches!(
        subscribe(&mut daemon).try_recv()?,
        Response::Error(_)
    ));
    listeners.pop();
    listeners.push(subscribe(&mut daemon));
    let (tx, mut ack) = oneshot::channel();
    daemon.handle(Request::Cancel(CancelJobOptions { id: JobRef::Id(id) }), tx);
    assert!(matches!(ack.try_recv()?, Response::Cancel));
    for mut listener in listeners {
        assert!(
            matches!(listener.try_recv()?, Response::Wait(job) if job.status == JobStatus::Cancelled)
        );
    }
    Ok(())
}

#[tokio::test]
async fn holds_share_fifo_and_wake_waiters_without_a_runner() -> Result<()> {
    let root = tempfile::tempdir()?;
    let queue = Queue::new(
        root.path().into(),
        Config {
            cores: 2,
            memory: 4,
            gpus: 1,
            reserve_cores: 0,
        },
    )?;
    let mut daemon = Daemon::new(queue, FakeRunner::default());
    let gpu = crate::model::Resources {
        cpus: 0,
        mem_gb: 0,
        gpus: 1,
    };
    let first = enqueue(&mut daemon, 1, 1, 1, 0)?;
    let hold = daemon.queue.hold("manual".into(), gpu)?;
    let next = enqueue(&mut daemon, 1, 1, 1, 0)?;
    daemon.schedule()?;
    let (tx, mut grant) = oneshot::channel();
    daemon.handle(Request::Wait(hold), tx);
    assert_eq!(daemon.waiters.len(), 1);
    daemon.runner.exits.remove(&first).unwrap().send(0).unwrap();
    reap(&mut daemon).await?;
    assert!(
        matches!(grant.try_recv()?, Response::Wait(j) if j.manual && j.status == JobStatus::Running)
    );
    assert!(daemon.active.is_empty());
    assert_eq!(daemon.runner.launches.len(), 1);
    let pending = daemon.queue.hold("withdraw".into(), gpu)?;
    let (tx, mut withdrawn) = oneshot::channel();
    daemon.handle(Request::Wait(pending), tx);
    daemon.dispatch(Request::Release(pending))?;
    assert!(matches!(withdrawn.try_recv()?, Response::Wait(j) if j.status == JobStatus::Cancelled));
    daemon.dispatch(Request::Release(hold))?;
    daemon.schedule()?;
    assert_eq!(daemon.runner.launches.last(), Some(&(next, vec![0])));
    daemon.shutdown().await
}
