use crate::protocol::{Request, Response};
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::oneshot,
    task::JoinSet,
    time::timeout,
};

// Keep at least half the descriptor budget for the runtime, jobs and helpers.
// sysconf returns -1 if no limit is available. Use a conservative fallback.
pub(super) fn max_clients() -> usize {
    let limit = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) };
    (usize::try_from(limit).unwrap_or(64) / 2).clamp(1, 256)
}

// Leave room for short requests such as cancel even with long-running jobs.
pub(super) fn max_waiters() -> usize {
    max_clients() * 3 / 4
}

const IO_TIMEOUT: Duration = Duration::from_secs(2);
type Pending = (Request, oneshot::Sender<Response>);

async fn read(stream: &mut UnixStream) -> Result<Request> {
    let mut bytes = Vec::new();
    timeout(
        IO_TIMEOUT,
        BufReader::new(stream.take(65537)).read_until(b'\n', &mut bytes),
    )
    .await??;
    ensure!(bytes.len() <= 65536, "request too large");
    ensure!(bytes.ends_with(b"\n"), "request must end with a newline");
    Ok(serde_json::from_slice(&bytes)?)
}

async fn connection(mut stream: UnixStream, tx: tokio::sync::mpsc::Sender<Pending>) -> Result<()> {
    let response = match read(&mut stream).await {
        Ok(request) => {
            let (reply, rx) = oneshot::channel();
            tx.send((request, reply)).await.context("daemon stopped")?;
            // A connection carries one request. EOF now means the client left.
            tokio::select! {
                result = rx => result?,
                _ = stream.read_u8() => return Ok(()),
            }
        }
        Err(e) => Response::Error(format!("{e:#}")),
    };
    let bytes = serde_json::to_vec(&response)?;
    for chunk in bytes.chunks(64 * 1024) {
        timeout(IO_TIMEOUT, stream.write_all(chunk)).await??;
    }
    Ok(())
}

pub struct Server {
    listener: UnixListener,
    clients: JoinSet<Result<()>>,
    _lock: fs::File,
}
impl Server {
    pub fn bind() -> Result<Self> {
        let root = crate::paths::runtime_dir()?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)?;
        ensure!(
            root.metadata()?.permissions().mode() & 0o077 == 0,
            "use a private ~/.rlurmd directory (mode 700)"
        );
        let lock = fs::File::create(root.join("daemon.lock"))?;
        lock.try_lock().context("daemon already running")?;
        let path = crate::paths::socket()?;
        if let Ok(meta) = path.symlink_metadata() {
            ensure!(
                meta.file_type().is_socket(),
                "unexpected file at {}",
                path.display()
            );
            fs::remove_file(&path)?;
        }
        let listener = UnixListener::bind(path)?;

        Ok(Self {
            listener,
            clients: JoinSet::new(),
            _lock: lock,
        })
    }

    pub async fn drain(&mut self) {
        let _ = timeout(IO_TIMEOUT, async {
            while self.clients.join_next().await.is_some() {}
        })
        .await;
    }

    pub async fn serve(&mut self, tx: tokio::sync::mpsc::Sender<Pending>) -> Result<()> {
        let limit = max_clients();
        let clients = &mut self.clients;
        loop {
            tokio::select! {
                result = self.listener.accept(), if clients.len() < limit => {
                    match result {
                        Ok((stream,_))=>{ clients.spawn(connection(stream,tx.clone())); }
                        Err(error)=>{
                            warn!("socket accept failed: {error}");
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    }
                }
                Some(result) = clients.join_next(), if !clients.is_empty() => {
                    match result {
                        Ok(Ok(()))=>{},
                        Ok(Err(error))=>warn!("client connection: {error:#}"),
                        Err(error)=>warn!("client task: {error}"),
                    }
                }
            }
        }
    }
}
