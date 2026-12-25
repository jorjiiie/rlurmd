use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
/// Options for rlurmd job submission
pub struct SubmitJobOptions {
    /// CPU threads to use
    pub cpus: Option<usize>,

    /// Memory to use in GB
    pub mem_gb: Option<usize>,

    /// ID of a staged job.
    pub id: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum JobRef {
    Id(u64),
    Name(String),
}

impl std::str::FromStr for JobRef {
    type Err = std::convert::Infallible;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Ok(value
            .parse()
            .map(Self::Id)
            .unwrap_or_else(|_| Self::Name(value.into())))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobInfo {
    pub id: u64,
    pub name: String,
    pub priority: i32,
    pub status: JobStatus,
    pub cpus: Option<usize>,
    /// Memory limit in GB; unset while staging unless explicitly supplied.
    pub mem_gb: Option<usize>,
    pub gpus: usize,
    pub outcome: Option<Outcome>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Staging,
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StagedJob {
    pub dir: std::path::PathBuf,
    pub id: u64,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    LaunchError(String),
    RunnerError(String),
    CapacityLost,
    Exit(i32),
    Signal(i32),
}
