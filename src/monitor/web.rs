use crate::model::{Outcome, Status};
use anyhow::Result;
use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header, uri::Authority},
    middleware::{self, Next},
    response::{Html, Response},
    routing::get,
};
use std::{sync::Arc, time::Duration};
use tokio::sync::{Semaphore, watch};

type Snapshot = Option<Arc<super::Snapshot>>;

#[derive(Clone)]
struct Viewer {
    latest: watch::Receiver<Snapshot>,
    readers: Arc<Semaphore>,
}

impl Viewer {
    fn status(&self) -> Result<Arc<super::Snapshot>, StatusCode> {
        self.latest
            .borrow()
            .clone()
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)
    }
}

async fn status(
    State(view): State<Viewer>,
    headers: HeaderMap,
) -> Result<Json<Status>, StatusCode> {
    let snapshot = view.status()?;
    let mut public = (*snapshot.live).clone();
    let known = headers
        .get("x-rlurmd-history")
        .and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
    if known != Some(public.history_revision) {
        public.jobs.extend(snapshot.history.iter().cloned());
    }
    public.jobs_dir = None;
    // Diagnostic strings may contain local paths and other private details.
    for job in &mut public.jobs {
        job.info.cuda_visible_devices = None;
        if let Some(Outcome::LaunchError(s) | Outcome::RunnerError(s)) = &mut job.info.outcome {
            s.clear();
        }
    }
    Ok(Json(public))
}

async fn host(
    State(view): State<Viewer>,
) -> Result<Json<Vec<crate::model::HostSample>>, StatusCode> {
    view.status()?;
    let _permit = view
        .readers
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    match super::query(crate::protocol::Request::HostHistory).await {
        Ok(crate::protocol::Response::HostHistory(history)) => Ok(Json(history)),
        _ => Err(StatusCode::SERVICE_UNAVAILABLE),
    }
}

async fn metrics(
    State(view): State<Viewer>,
    Path(id): Path<u64>,
) -> Result<Json<super::metrics::Metrics>, StatusCode> {
    let snapshot = view.status()?;
    let job = snapshot
        .jobs()
        .find(|j| {
            j.info.id == id
                && !j.info.manual
                && (j.timing.started_ms.is_some()
                    || j.info.previous_session
                        && matches!(
                            j.info.status,
                            crate::model::JobStatus::Done
                                | crate::model::JobStatus::Failed
                                | crate::model::JobStatus::Cancelled
                                | crate::model::JobStatus::Interrupted
                        ))
        })
        .ok_or(StatusCode::NOT_FOUND)?;
    let gpu = job.info.gpus > 0;
    let root = snapshot
        .live
        .jobs_dir
        .clone()
        .ok_or(StatusCode::NOT_FOUND)?;
    let permit = view
        .readers
        .try_acquire_owned()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        super::metrics::read(&root, id, gpu)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .map(Json)
    .map_err(|_| StatusCode::NOT_FOUND)
}

async fn protect(
    State(hosts): State<Arc<Vec<String>>>,
    req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|s| s.to_str().ok())
        .and_then(|s| s.parse::<Authority>().ok())
        .ok_or(StatusCode::BAD_REQUEST)?;
    if !hosts.iter().any(|h| h.eq_ignore_ascii_case(host.host())) {
        return Err(StatusCode::FORBIDDEN);
    }
    let mut response = next.run(req).await;
    let h = response.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(
        "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self' data:; base-uri 'none'; form-action 'none'"));
    h.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
    Ok(response)
}

#[tokio::main(flavor = "current_thread")]
pub async fn web(port: u16, mut hosts: Vec<String>) -> Result<()> {
    hosts.extend(["localhost".into(), "127.0.0.1".into()]);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    let (tx, latest) = watch::channel(None);
    // One bounded read per tick, shared by all browser tabs. No stale
    // snapshot is served while the scheduler is disconnected.
    tokio::spawn(async move {
        let mut cache = super::Cache::default();
        loop {
            let state = cache.snapshot().await.ok().map(Arc::new);
            if tx.send(state).is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
    let app = Router::new()
        .route(
            "/",
            get(async || Html(include_str!("../../frontend/index.html"))),
        )
        .route(
            "/style.css",
            get(async || {
                (
                    [(header::CONTENT_TYPE, "text/css")],
                    include_str!("../../frontend/style.css"),
                )
            }),
        )
        .route(
            "/app.js",
            get(async || {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("../../frontend/app.js"),
                )
            }),
        )
        .route("/api/status", get(status))
        .route("/api/host", get(host))
        .route("/api/jobs/{id}/metrics", get(metrics))
        .layer(middleware::from_fn_with_state(Arc::new(hosts), protect))
        .with_state(Viewer {
            latest,
            readers: Arc::new(Semaphore::new(4)),
        });
    println!("Read-only dashboard at http://{}/", listener.local_addr()?);
    axum::serve(listener, app).await?;
    Ok(())
}
