use super::{job::PreparedJob, scheduler::Resources};
use crate::model;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JobConfig {
    resources: Resources,
    job: JobSettings,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JobSettings {
    python: Option<String>,
    name: String,
    #[serde(default)]
    priority: i32,
}

pub(super) fn prepare_job(bytes: &[u8], options: &model::SubmitJobOptions) -> Result<PreparedJob> {
    ensure!(
        options.cpus.is_none_or(|n| n > 0),
        "CPU count must be positive"
    );
    ensure!(
        options.mem_gb.is_none_or(|n| n > 0),
        "memory limit must be positive"
    );
    let config = read_job_config(bytes).context("invalid job.toml")?;

    ensure!(
        config.resources.cpus > 0,
        "invalid job.toml: resources.cpus must be greater than zero"
    );
    ensure!(
        config.resources.mem_gb > 0,
        "invalid job.toml: resources.mem_gb must be greater than zero"
    );
    ensure!(
        !config.job.name.trim().is_empty(),
        "invalid job.toml: job.name must not be empty"
    );

    Ok(PreparedJob {
        name: config.job.name,
        priority: config.job.priority,
        resources: Resources {
            cpus: options.cpus.unwrap_or(config.resources.cpus),
            mem_gb: options.mem_gb.unwrap_or(config.resources.mem_gb),
            gpus: config.resources.gpus,
        },
        execution: super::job::Execution::Python(
            config.job.python.unwrap_or_else(|| "python3".into()),
        ),
    })
}

pub(super) const MAX_JOB_CONFIG_BYTES: usize = 64 * 1024;

fn read_job_config(contents: &[u8]) -> Result<JobConfig> {
    ensure!(
        contents.len() <= MAX_JOB_CONFIG_BYTES,
        "job.toml exceeds the {MAX_JOB_CONFIG_BYTES}-byte limit"
    );
    let contents = std::str::from_utf8(contents).context("job.toml must be UTF-8 text")?;
    toml::from_str(contents).context("could not parse job.toml")
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID_CONFIG: &str =
        "[resources]\ncpus = 1\nmem_gb = 2\ngpus = 0\n[job]\nname = 'test'\n";

    #[test]
    fn config_accepts_the_size_limit_and_defaults_priority() -> Result<()> {
        let mut contents = VALID_CONFIG.to_owned();
        contents.push('#');
        contents.extend(std::iter::repeat_n(
            'x',
            MAX_JOB_CONFIG_BYTES - contents.len(),
        ));
        let config = read_job_config(contents.as_bytes())?;
        assert_eq!(config.job.priority, 0);
        assert_eq!(config.resources.mem_gb, 2);
        Ok(())
    }

    #[test]
    fn config_rejects_oversized_input() {
        let contents = vec![b'x'; MAX_JOB_CONFIG_BYTES * 2];

        let error = read_job_config(&contents).err().expect("oversized config");
        assert!(error.to_string().contains("exceeds"));
    }

    #[test]
    fn config_rejects_unknown_fields_at_every_level() {
        for contents in [
            format!("unexpected = true\n{VALID_CONFIG}"),
            VALID_CONFIG.replace("cpus = 1", "cpus = 1\ncpu = 2"),
            format!("{VALID_CONFIG}prioroty = 100\n"),
        ] {
            let error = read_job_config(contents.as_bytes())
                .err()
                .expect("unknown field");
            assert!(format!("{error:#}").contains("unknown field"));
        }
    }

    #[test]
    fn config_rejects_invalid_utf8_and_invalid_toml() {
        assert!(read_job_config(&b"\xff"[..]).is_err());
        assert!(read_job_config(&b"[resources"[..]).is_err());
    }
}
