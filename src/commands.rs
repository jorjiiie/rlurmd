use crate::{
    client, daemon,
    protocol::{self, Request},
};
use bpaf::{Parser, construct};

impl protocol::SubmitJobOptions {
    pub fn parser() -> impl Parser<Self> {
        let cpus = bpaf::long("cpus")
            .help("CPU threads to use (override)")
            .argument::<usize>("CPUS")
            .optional();
        let mem_gb = bpaf::long("memory-limit")
            .help("Memory to use in GB (override)")
            .argument::<usize>("MEMORY_LIMIT")
            .optional();
        let id = bpaf::positional::<u64>("ID").help("Staged job to submit (ID)");

        construct!(Self { cpus, mem_gb, id })
    }
}

impl protocol::CancelJobOptions {
    pub fn parser() -> impl Parser<Self> {
        let id = bpaf::positional::<protocol::JobRef>("JOB").help("Job to cancel (ID or name)");
        construct!(Self { id })
    }
}

impl daemon::Config {
    pub fn parser() -> impl bpaf::Parser<Self> {
        let memory = bpaf::long("memory")
            .help("Available RAM in GB")
            .argument("GB");
        let cores = bpaf::long("cores")
            .help("Scheduling capacity in logical CPU threads")
            .argument("COUNT");
        let reserve_cores = bpaf::long("reserve-cores")
            .help("Exclude N physical cores and their SMT siblings from Linux jobs")
            .argument("N")
            .fallback(0);
        let gpus = bpaf::long("gpus").argument("COUNT").fallback(0);
        bpaf::construct!(Self {
            memory,
            cores,
            reserve_cores,
            gpus
        })
    }
}

enum Command {
    Daemon(
        daemon::Config,
        Option<std::path::PathBuf>,
        daemon::CgroupOptions,
        u64,
    ),
    Client(Request),
}

impl Command {
    fn parser() -> impl Parser<Self> {
        let dir = bpaf::long("dir")
            .help("Directory for jobs and records")
            .argument::<std::path::PathBuf>("PATH")
            .optional();
        let config = daemon::Config::parser();
        let delegated = bpaf::long("delegated")
            .help("Manage the daemon's dedicated delegated Linux cgroup v2 subtree")
            .switch();
        let memory = bpaf::long("enforce-memory")
            .help("Limit each job to its requested RAM in GiB")
            .switch();
        let cpu = bpaf::long("enforce-cpu")
            .help("Limit each job to its requested CPU bandwidth")
            .switch();
        let pids = bpaf::long("pids-limit")
            .help("Maximum tasks (including threads) per job")
            .argument::<usize>("COUNT")
            .optional();
        let groups = construct!(daemon::CgroupOptions {
            delegated,
            memory,
            cpu,
            pids
        });
        let sample_ms = bpaf::long("sample-ms")
            .help("Resource sampling interval in milliseconds (default 250, GPU unchanged)")
            .argument::<u64>("MS")
            .guard(
                |v| (100..=60_000).contains(v),
                "expected 100 to 60000 milliseconds",
            )
            .fallback(250);
        let daemon = construct!(config, dir, groups, sample_ms)
            .map(|(config, dir, groups, sample_ms)| Command::Daemon(config, dir, groups, sample_ms))
            .to_options()
            .command("daemon")
            .help("Run the scheduler");
        let stage = bpaf::pure(())
            .map(|_| Command::Client(Request::Stage))
            .to_options()
            .command("stage")
            .help("Create a job directory");
        let ls = bpaf::pure(())
            .map(|_| Command::Client(Request::Ls))
            .to_options()
            .command("ls")
            .help("List jobs in this session");
        let submit = protocol::SubmitJobOptions::parser()
            .map(|args| Command::Client(Request::Submit(args)))
            .to_options()
            .command("submit")
            .help("Queue a staged job");
        let cancel = protocol::CancelJobOptions::parser()
            .map(|args| Command::Client(Request::Cancel(args)))
            .to_options()
            .command("cancel")
            .help("Cancel a queued or running job");
        let id = bpaf::positional::<u64>("ID");
        let wait = id
            .clone()
            .map(|id| Command::Client(Request::Wait(id)))
            .to_options()
            .command("wait")
            .help("Wait for a submitted job and print its final status");
        let value = bpaf::any::<i32, _, _>("PRIORITY", Some);
        let priority = construct!(id, value)
            .map(|(id, priority)| Command::Client(Request::Priority { id, priority }))
            .to_options()
            .command("priority")
            .help("Change a queued job’s priority");
        construct!([daemon, stage, ls, submit, cancel, priority, wait])
    }
}

pub fn run() -> anyhow::Result<()> {
    match Command::parser().run() {
        Command::Daemon(config, dir, groups, sample_ms) => {
            daemon::run(config, dir, groups, sample_ms)
        }
        Command::Client(request) => {
            let response = client::send(request)?;
            if let protocol::Response::Error(message) = response {
                anyhow::bail!("{message}")
            }
            println!("{}", serde_json::to_string(&response)?);
            if let protocol::Response::Wait(job) = response
                && job.status != protocol::JobStatus::Done
            {
                anyhow::bail!("job {} ended with status {:?}", job.id, job.status);
            }
            Ok(())
        }
    }
}
