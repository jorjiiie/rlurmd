//! Match GPU UUIDs to scheduler slots. The optional dmon stream reports
//! physical indices, so join it to the primary stream by index, never row order.
use crate::model::HostGpu;
use anyhow::{Context, Result};
use std::{
    collections::HashMap,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    sync::watch,
    task::JoinHandle,
    time,
};

const QUERY: &str = concat!(
    "--query-gpu=uuid,index,utilization.gpu,memory.used,memory.total,",
    "power.draw,temperature.gpu,clocks.current.sm,clocks.current.memory,utilization.memory"
);
const FRESH: Duration = Duration::from_secs(3);
type Slots = Vec<Option<(Instant, u32, HostGpu)>>;
type Counters = HashMap<u32, (Instant, [Option<u32>; 4])>;

pub(super) struct Readings {
    slots: watch::Receiver<Slots>,
    counters: watch::Receiver<Counters>,
}

impl Readings {
    pub fn latest(&self) -> Vec<Option<HostGpu>> {
        let counters = self.counters.borrow();
        self.slots
            .borrow()
            .iter()
            .map(|slot| {
                let (time, index, sample) = slot.as_ref()?;
                if time.elapsed() >= FRESH {
                    return None;
                }
                let mut sample = sample.clone();
                if let Some((t, fields)) = counters.get(index)
                    && t.elapsed() < FRESH
                {
                    [
                        sample.sm_util,
                        sample.sm_occupancy,
                        sample.tensor_active,
                        sample.dram_bw_util,
                    ] = *fields;
                }
                Some(sample)
            })
            .collect()
    }
}

fn parse(devices: &[&str], line: &str) -> Option<(usize, u32, HostGpu)> {
    let mut fields = line.split(',').map(str::trim);
    let uuid = fields.next()?;
    let slot = devices.iter().position(|s| s.eq_ignore_ascii_case(uuid))?;
    let index = fields.next()?.parse().ok()?;
    let sample = HostGpu {
        utilization: fields.next()?.parse().ok().filter(|n| *n <= 100),
        memory_mib: fields.next()?.parse().ok(),
        total_mib: fields.next()?.parse().ok(),
        watts: fields.next()?.parse::<f64>().ok().filter(|n| n.is_finite()),
        temperature_c: fields.next()?.parse().ok(),
        sm_mhz: fields.next()?.parse().ok(),
        memory_mhz: fields.next()?.parse().ok(),
        memory_busy: fields.next()?.parse().ok().filter(|n| *n <= 100),
        ..Default::default()
    };
    fields.next().is_none().then_some((slot, index, sample))
}

#[derive(Default)]
struct Dmon(Vec<String>);
impl Dmon {
    fn ingest(&mut self, line: &str, tx: &watch::Sender<Counters>) -> Result<()> {
        if let Some(header) = line.trim().strip_prefix('#') {
            self.0 = header.split(',').map(|s| s.trim().to_lowercase()).collect();
            return Ok(());
        }
        let row: Vec<_> = line.split(',').map(str::trim).collect();
        let get = |key: &str| {
            row.get(self.0.iter().position(|s| s == key)?)?
                .parse::<u32>()
                .ok()
        };
        let index = get("gpu").context("invalid dmon GPU index")?;
        let fields = ["smutil", "smocc", "mmaact", "dram"].map(|k| get(k).filter(|&v| v <= 100));
        tx.send_modify(|data| {
            data.insert(index, (Instant::now(), fields));
        });
        Ok(())
    }
}

async fn stream(args: &[&str], mut ingest: impl FnMut(&str) -> Result<()>) -> Result<()> {
    let mut child = Command::new("nvidia-smi")
        .args(args)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .context("starting nvidia-smi")?;
    let mut lines = BufReader::new(child.stdout.take().context("missing GPU pipe")?).lines();
    let result = async {
        loop {
            let row = time::timeout(Duration::from_secs(8), lines.next_line())
                .await
                .context("nvidia-smi stalled")??
                .context("nvidia-smi exited")?;
            ingest(&row)?;
        }
    }
    .await;
    let _ = child.kill().await;
    result
}

pub(super) fn start(mask: &str) -> (Option<JoinHandle<()>>, Readings) {
    let count = if mask.is_empty() {
        0
    } else {
        mask.split(',').count()
    };
    let (basic, slots) = watch::channel(vec![None; count]);
    let (gpm, counters) = watch::channel(HashMap::new());
    let task = (count > 0).then(|| {
        let mask = mask.to_owned();
        tokio::spawn(async move {
            let devices: Vec<_> = mask.split(',').collect();
            let primary = async {
                loop {
                    let result = stream(
                        &[
                            "-i",
                            &mask,
                            QUERY,
                            "--format=csv,noheader,nounits",
                            "--loop-ms",
                            "1000",
                        ],
                        |row| {
                            let (slot, index, sample) =
                                parse(&devices, row).context("invalid GPU sample")?;
                            basic.send_modify(|slots| {
                                slots[slot] = Some((Instant::now(), index, sample))
                            });
                            Ok(())
                        },
                    )
                    .await;
                    if let Err(e) = result {
                        warn!("host GPU metrics: {e:#}. Retrying in 30s");
                    }
                    basic.send_modify(|s| s.fill(None));
                    time::sleep(Duration::from_secs(30)).await;
                }
            };
            let advanced = async {
                let mut parser = Dmon::default();
                if let Err(e) = stream(
                    &[
                        "dmon",
                        "-i",
                        &mask,
                        "-s",
                        "m",
                        "--gpm-metrics",
                        "2,3,5,10",
                        "--format",
                        "csv,nounit",
                    ],
                    |row| parser.ingest(row, &gpm),
                )
                .await
                {
                    warn!("optional GPU performance counters unavailable: {e:#}");
                }
            };
            tokio::join!(primary, advanced);
        })
    });
    (task, Readings { slots, counters })
}

#[test]
fn maps_by_uuid_and_index_and_preserves_unavailable_values() {
    let ids = ["GPU-b", "GPU-a"];
    let (slot, index, sample) =
        parse(&ids, "GPU-A, 4, 30, 256, 4096, [N/A], 50, 2100, 6000, 40").unwrap();
    assert_eq!(slot, 1);
    assert_eq!(index, 4);
    assert_eq!(sample.utilization, Some(30));
    assert_eq!(sample.watts, None);
    assert_eq!(sample.sm_mhz, Some(2100));
    assert!(parse(&ids, "GPU-a, 0").is_none());
    let (_, slots) = watch::channel(vec![None, Some((Instant::now(), index, sample))]);
    let (tx, counters) = watch::channel(HashMap::new());
    let mut parser = Dmon::default();
    parser
        .ingest("#gpu, fb, smocc, smutil, mmaact, dram", &tx)
        .unwrap();
    parser.ingest("4, 50, 17, 63, -, 29", &tx).unwrap();
    let readings = Readings { slots, counters }.latest();
    let gpu = readings[1].as_ref().unwrap();
    assert_eq!(gpu.sm_util, Some(63));
    assert_eq!(gpu.tensor_active, None);
    assert_eq!(gpu.dram_bw_util, Some(29));
}
