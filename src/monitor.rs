//! Read-only clients. No browser input is forwarded to the Unix socket.
mod metrics;
mod terminal;
mod web;

use crate::{
    model::{JobView, Status},
    protocol::{Request, Response},
};
use anyhow::{Context, Result, bail};
use std::{sync::Arc, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub use terminal::top;
pub use web::web;

async fn query(request: Request) -> Result<Response> {
    tokio::time::timeout(Duration::from_secs(2), async {
        let mut socket = tokio::net::UnixStream::connect(crate::paths::socket()?)
            .await
            .context("cannot connect to rlurmd")?;
        let mut request = serde_json::to_vec(&request)?;
        request.push(b'\n');
        socket.write_all(&request).await?;
        let mut bytes = Vec::new();
        socket.read_to_end(&mut bytes).await?;
        Ok(serde_json::from_slice(&bytes)?)
    })
    .await
    .context("scheduler timed out")?
}

// The first active_count rows are always live. A matching revision lets
// viewers reuse the immutable history without resending it every second.
#[derive(Default)]
struct Cache {
    revision: Option<u64>,
    history: Arc<Vec<JobView>>,
}

struct Snapshot {
    live: Box<Status>,
    history: Arc<Vec<JobView>>,
}
impl Snapshot {
    fn jobs(&self) -> impl Iterator<Item = &JobView> {
        self.live.jobs.iter().chain(self.history.iter())
    }
}

impl Cache {
    async fn snapshot(&mut self) -> Result<Snapshot> {
        let Response::Status(mut live) = query(Request::Monitor(self.revision)).await? else {
            bail!("daemon does not support monitoring, restart it after upgrading")
        };
        anyhow::ensure!(live.active_count <= live.jobs.len(), "invalid snapshot");
        if self.revision != Some(live.history_revision) {
            self.history = Arc::new(live.jobs.split_off(live.active_count));
            self.revision = Some(live.history_revision);
        }
        Ok(Snapshot {
            live,
            history: self.history.clone(),
        })
    }
}
