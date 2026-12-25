//! Map scheduler slots to the daemon's allowed CUDA identities exactly once.
use anyhow::{Context, Result, ensure};
use std::collections::HashSet;

pub struct Devices(Vec<String>);

impl Devices {
    pub async fn discover(count: usize) -> Result<Self> {
        if count == 0 {
            return Ok(Self(Vec::new()));
        }
        let mask = std::env::var_os("CUDA_VISIBLE_DEVICES")
            .map(|v| {
                v.into_string()
                    .map_err(|_| anyhow::anyhow!("invalid CUDA_VISIBLE_DEVICES"))
            })
            .transpose()?;
        let pool = Self::parse(count, mask.as_deref())?;
        if pool.0[0].starts_with("GPU-") {
            return Ok(pool);
        }
        // CUDA ordinals and nvidia-smi indices can refer to different cards.
        // Query the driver in a disposable process with the inherited mask.
        match Self::resolve_ordinals(count).await {
            Ok(resolved) => Ok(resolved),
            Err(error) => {
                eprintln!(
                    "CUDA UUID lookup failed, retaining ordinals without GPU metrics: {error:#}"
                );
                Ok(pool)
            }
        }
    }

    async fn resolve_ordinals(count: usize) -> Result<Self> {
        let output = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tokio::process::Command::new("python3")
                .args(["-I", "-S", "-c", include_str!("cuda_devices.py")])
                .arg(count.to_string())
                .kill_on_drop(true)
                .output(),
        )
        .await??;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        let ids = std::str::from_utf8(&output.stdout)?.trim();
        ensure!(ids.starts_with("GPU-"), "expected CUDA UUIDs");
        Self::parse(count, Some(ids))
    }

    fn parse(count: usize, mask: Option<&str>) -> Result<Self> {
        let Some(mask) = mask else {
            return Ok(Self((0..count).map(|i| i.to_string()).collect()));
        };
        let mut ids = Vec::new();
        let mut seen = HashSet::new();
        for token in mask.split(',').map(str::trim) {
            let id = if let Ok(n) = token.parse::<u32>() {
                n.to_string()
            } else {
                let uuid = token
                    .strip_prefix("GPU-")
                    .context("expected a CUDA ordinal or GPU UUID")?;
                ensure!(
                    uuid.len() == 36
                        && uuid
                            .bytes()
                            .enumerate()
                            .all(|(i, b)| if [8, 13, 18, 23].contains(&i) {
                                b == b'-'
                            } else {
                                b.is_ascii_hexdigit()
                            }),
                    "use full GPU UUIDs"
                );
                token.to_owned()
            };
            ensure!(
                seen.insert(id.to_ascii_lowercase()),
                "duplicate CUDA device"
            );
            ids.push(id);
        }
        ensure!(ids.len() >= count, "--gpus exceeds CUDA_VISIBLE_DEVICES");
        ensure!(
            ids.iter()
                .all(|id| id.starts_with("GPU-") == ids[0].starts_with("GPU-")),
            "mixed CUDA ordinals and UUIDs"
        );
        ids.truncate(count);
        Ok(Self(ids))
    }

    pub fn select(&self, slots: &[usize]) -> String {
        slots
            .iter()
            .map(|&i| self.0[i].as_str())
            .collect::<Vec<_>>()
            .join(",")
    }
}

#[test]
fn respects_pool() {
    assert_eq!(
        Devices::parse(2, Some("3,1,0")).unwrap().select(&[1, 0]),
        "1,3"
    );
    for mask in ["", "-1", "1", "1,01", "3,3", "1,invalid"] {
        assert!(Devices::parse(2, Some(mask)).is_err());
    }
}
