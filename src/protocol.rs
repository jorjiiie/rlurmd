pub use crate::model::{JobInfo, JobRef, JobStatus, StagedJob as StageResponse, SubmitJobOptions};
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CancelJobOptions {
    /// Reference to a queued or running job: ID or name.
    pub id: JobRef,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    Hold {
        name: String,
        resources: crate::model::Resources,
    },
    Release(u64),
    Wait(u64),
    Priority {
        id: u64,
        priority: i32,
    },
    Stage,
    Submit(SubmitJobOptions),
    Cancel(CancelJobOptions),
    Ls,
    Status,
    Monitor(Option<u64>),
    HostHistory,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Response {
    Hold(JobInfo),
    Wait(JobInfo),
    Updated,
    Error(String),
    Stage(StageResponse),
    Submit(SubmitResponse),
    Cancel,
    Ls(LsResponse),
    Status(Box<crate::model::Status>),
    HostHistory(Vec<crate::model::HostSample>),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubmitResponse {}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LsResponse {
    pub jobs: Vec<JobInfo>,
}

#[test]
fn numeric_ids_and_names_have_distinct_wire_types() {
    let options = SubmitJobOptions {
        id: 42,
        cpus: None,
        mem_gb: None,
    };
    assert_eq!(serde_json::to_value(options).unwrap()["id"], 42);
    for (value, expected) in [
        ("42", JobRef::Id(42)),
        ("train", JobRef::Name("train".into())),
    ] {
        let reference = value.parse::<JobRef>().unwrap();
        assert_eq!(reference, expected);
        let wire = serde_json::to_string(&reference).unwrap();
        assert_eq!(serde_json::from_str::<JobRef>(&wire).unwrap(), expected);
    }
}
