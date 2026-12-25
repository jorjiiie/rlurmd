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
        let requested = mask.as_deref().map(|m| Self::parse(count, m)).transpose()?;
        // Ask CUDA in a disposable process so ordinals follow the inherited
        // mask and CUDA_DEVICE_ORDER, independent of nvidia-smi ordering.
        let resolved = Self::probe(count)
            .await
            .with_context(|| format!("cannot verify --gpus {count} with CUDA"))?;
        if let Some(requested) = requested
            && requested.0[0].starts_with("GPU-")
        {
            ensure!(
                requested
                    .0
                    .iter()
                    .zip(&resolved.0)
                    .all(|(a, b)| a.eq_ignore_ascii_case(b)),
                "CUDA device UUIDs do not match CUDA_VISIBLE_DEVICES"
            );
        }
        Ok(resolved)
    }

    async fn probe(count: usize) -> Result<Self> {
        let output = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tokio::process::Command::new("python3")
                .args(["-I", "-S", "-c", include_str!("cuda_devices.py")])
                .arg(count.to_string())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .context("CUDA probe timed out")?
        .context("running python3 CUDA probe")?;
        ensure!(
            output.status.success(),
            "CUDA probe exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
        let ids = std::str::from_utf8(&output.stdout)?.trim();
        ensure!(ids.starts_with("GPU-"), "expected CUDA UUIDs");
        Self::parse(count, ids)
    }

    fn parse(count: usize, mask: &str) -> Result<Self> {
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
    assert_eq!(Devices::parse(2, "3,1,0").unwrap().select(&[1, 0]), "1,3");
    for mask in ["", "-1", "1", "1,01", "3,3", "1,invalid"] {
        assert!(Devices::parse(2, mask).is_err());
    }
}
