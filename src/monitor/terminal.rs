use crate::model::{JobStatus, JobView};
use anyhow::Result;
use crossterm::{
    cursor,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::{
    io::{self, IsTerminal, Write},
    time::{Duration, Instant},
};

fn elapsed(ms: u64) -> String {
    let s = ms / 1000;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

fn order(job: &JobView) -> (u8, std::cmp::Reverse<i32>, std::cmp::Reverse<u64>) {
    use std::cmp::Reverse;
    let (group, priority) = match job.info.status {
        JobStatus::Running => (0, 0),
        JobStatus::Queued => (1, job.info.priority),
        JobStatus::Staging => (2, 0),
        _ => (3, 0),
    };
    (
        group,
        Reverse(priority),
        Reverse(job.timing.finished_ms.unwrap_or(0)),
    )
}

fn lines(snapshot: &super::Snapshot) -> Vec<String> {
    let status = &snapshot.live;
    let (c, r, q) = (status.capacity, status.reserved, status.quarantined);
    let mut jobs: Vec<_> = snapshot.jobs().collect();
    jobs.sort_by_key(|job| order(job));
    let count = |state| jobs.iter().filter(|j| j.info.status == state).count();
    let mut result = vec![
        format!(
            "rlurmd    up {}    {} running    {} queued    {} failed    {} total",
            elapsed(status.now_ms.saturating_sub(status.session_ms)),
            count(JobStatus::Running),
            count(JobStatus::Queued),
            count(JobStatus::Failed),
            jobs.len()
        ),
        format!(
            "Reserved  CPU {}/{}    RAM {}/{} GiB    GPU {}/{}",
            r.cpus, c.cpus, r.mem_gb, c.mem_gb, r.gpus, c.gpus
        ),
    ];
    if let Some(host) = &status.host {
        let pct = |p: Option<f64>| p.map_or_else(|| "-".into(), |p| format!("{p:.0}%"));
        let gpu = host
            .gpus
            .iter()
            .map(|s| pct(s.as_ref().and_then(|g| g.utilization.map(f64::from))))
            .collect::<Vec<_>>();
        result.push(if status.now_ms.saturating_sub(host.unix_ms) > 3500 {
            "! Host metrics stale".into()
        } else {
            format!(
                "Host      CPU {}    RAM {:.1}/{:.1} GiB    Load {:.2}    GPU {}",
                pct(host.cpu_percent),
                host.memory_bytes as f64 / 1073741824.,
                host.memory_total_bytes as f64 / 1073741824.,
                host.load[0],
                if gpu.is_empty() {
                    "-".into()
                } else {
                    gpu.join(",")
                }
            )
        });
    }
    if q.cpus > 0 {
        result.push(format!(
            "! Quarantined: {} CPU, {} GiB RAM, {} GPU",
            q.cpus, q.mem_gb, q.gpus
        ));
    }
    result.push(format!(
        "{:<16} {:<11} {:>4} {:>5} {:>4} {:>5} {:>9}  NAME",
        "ID", "STATUS", "CPU", "GiB", "GPU", "PRIO", "RUN TIME"
    ));
    if jobs.is_empty() {
        result.push("No jobs recorded.".into());
    }
    for job in jobs {
        let j = &job.info;
        let runtime = job
            .timing
            .started_ms
            .filter(|_| !j.previous_session || job.timing.finished_ms.is_some())
            .map(|start| {
                elapsed(
                    job.timing
                        .finished_ms
                        .unwrap_or(status.now_ms)
                        .saturating_sub(start),
                )
            })
            .unwrap_or_else(|| "-".into());
        let field = |v: Option<usize>| v.map_or_else(|| "-".into(), |n| n.to_string());
        let state = if job.quarantined {
            "QUARANTINE".into()
        } else if j.manual {
            match j.status {
                JobStatus::Running => "Held".into(),
                JobStatus::Queued => "Hold queue".into(),
                JobStatus::Done => "Released".into(),
                _ => format!("{:?}", j.status),
            }
        } else {
            format!("{:?}", j.status)
        };
        let name: String = j
            .name
            .chars()
            .map(|ch| if ch.is_control() { ' ' } else { ch })
            .collect();
        result.push(format!(
            "{:<16} {:<11} {:>4} {:>5} {:>4} {:>5} {:>9}  {}",
            j.id,
            state,
            field(j.cpus),
            field(j.mem_gb),
            j.gpus,
            j.priority,
            runtime,
            name
        ));
    }
    result
}

struct Screen;
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), cursor::Show, LeaveAlternateScreen);
        let _ = terminal::disable_raw_mode();
    }
}

#[tokio::main(flavor = "current_thread")]
pub async fn top(once: bool) -> Result<()> {
    let mut out = io::stdout();
    let mut cache = super::Cache::default();
    if once || !out.is_terminal() || !io::stdin().is_terminal() {
        writeln!(out, "{}", lines(&cache.snapshot().await?).join("\n"))?;
        return Ok(());
    }
    terminal::enable_raw_mode()?;
    let _guard = Screen;
    execute!(out, EnterAlternateScreen, cursor::Hide)?;
    let mut offset = 0usize;
    let mut next = Instant::now();
    let mut rows = Vec::new();
    loop {
        if Instant::now() >= next {
            rows = match cache.snapshot().await {
                Ok(status) => lines(&status),
                Err(e) => vec![format!("Offline - {e:#}. Retrying...")],
            };
            next = Instant::now() + Duration::from_secs(1);
        }
        let (w, h) = terminal::size()?;
        let header = rows
            .iter()
            .position(|s| s.starts_with("ID "))
            .map_or(rows.len(), |i| i + 1);
        let page = (h as usize).saturating_sub(header + 1);
        offset = offset.min(rows.len().saturating_sub(header + page));
        let visible = rows[..header]
            .iter()
            .chain(rows.iter().skip(header + offset).take(page));
        let mut frame = String::new();
        for line in visible.take(h.saturating_sub(1) as usize) {
            frame.extend(
                line.chars()
                    .filter(|c| !c.is_control())
                    .take(w.saturating_sub(1) as usize),
            );
            frame.push_str("\r\n");
        }
        frame.extend(
            "Up/Down scroll    q quit"
                .chars()
                .take(w.saturating_sub(1) as usize),
        );
        execute!(out, cursor::MoveTo(0, 0), Clear(ClearType::All))?;
        out.write_all(frame.as_bytes())?;
        out.flush()?;
        if event::poll(next.saturating_duration_since(Instant::now()))?
            && let Event::Key(key) = event::read()?
            && key.kind != KeyEventKind::Release
        {
            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => break,
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => break,
                KeyCode::Up | KeyCode::Char('k') => offset = offset.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => offset += 1,
                KeyCode::PageDown => offset += page,
                KeyCode::PageUp => offset = offset.saturating_sub(page),
                KeyCode::Home => offset = 0,
                _ => {}
            }
        }
    }
    Ok(())
}
