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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub previous_session: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub manual: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cuda_visible_devices: Option<String>,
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
    Interrupted,
    Abandoned,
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
    Released,
    Exit(i32),
    Signal(i32),
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resources {
    pub cpus: usize,
    pub mem_gb: usize,
    pub gpus: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Timing {
    pub submitted_ms: Option<u64>,
    pub started_ms: Option<u64>,
    pub finished_ms: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JobView {
    #[serde(flatten)]
    pub info: JobInfo,
    #[serde(flatten)]
    pub timing: Timing,
    #[serde(default)]
    pub gpu_slots: Vec<usize>,
    #[serde(default)]
    pub quarantined: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Status {
    pub history_revision: u64,
    pub active_count: usize,
    pub host: Option<HostSample>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jobs_dir: Option<std::path::PathBuf>,
    pub now_ms: u64,
    pub session_ms: u64,
    pub capacity: Resources,
    pub reserved: Resources,
    pub quarantined: Resources,
    pub jobs: Vec<JobView>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HostSample {
    pub unix_ms: u64,
    pub cpu_percent: Option<f64>,
    pub iowait_percent: Option<f64>,
    pub memory_bytes: u64,
    pub memory_total_bytes: u64,
    pub swap_bytes: u64,
    pub swap_total_bytes: u64,
    pub load: [f64; 3],
    pub running: u64,
    pub tasks: u64,
    pub blocked: u64,
    pub context_switches: u64,
    pub gpus: Vec<Option<HostGpu>>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HostGpu {
    pub sm_mhz: Option<u32>,
    pub memory_mhz: Option<u32>,
    pub memory_busy: Option<u32>,
    pub sm_util: Option<u32>,
    pub sm_occupancy: Option<u32>,
    pub tensor_active: Option<u32>,
    pub dram_bw_util: Option<u32>,
    pub utilization: Option<u32>,
    pub memory_mib: Option<u64>,
    pub total_mib: Option<u64>,
    pub watts: Option<f64>,
    pub temperature_c: Option<u32>,
}
