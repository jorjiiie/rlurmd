use super::super::job::PreparedJob;
use super::*;
use crate::model as protocol;

const VALID_CONFIG: &str = "[resources]\ncpus = 1\nmem_gb = 2\ngpus = 0\n[job]\nname = 'test'\n";

fn prepared() -> PreparedJob {
    PreparedJob {
        name: "hold-gpu".into(),
        priority: 0,
        resources: Resources {
            cpus: 1,
            mem_gb: 1,
            gpus: 1,
        },
        execution: Execution::Python("python3".into()),
    }
}

#[test]
fn cancels_queued_jobs_by_name_or_id_and_keeps_them_visible() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut state = Queue::new(root.path().into(), capacity())?;
    state.jobs.push(Job {
        timing: Default::default(),
        id: 42,
        state: JobState::Submitted {
            spec: prepared(),
            phase: Phase::Queued,
        },
    });
    let id = state.resolve(&JobRef::Name("hold-gpu".into()))?;
    state.cancel_queued(id)?;
    let listed = state.list();
    assert_eq!(listed[0].status, protocol::JobStatus::Cancelled);
    assert_eq!(listed[0].name, "hold-gpu");
    assert_eq!(listed[0].gpus, 1);
    state.cancel_queued(42)?;
    assert!(state.resolve(&JobRef::Name("missing".into())).is_err());
    Ok(())
}

fn capacity() -> Config {
    Config {
        reserve_cores: 0,
        memory: 128,
        cores: 16,
        gpus: 2,
    }
}

struct Fixture {
    _root: tempfile::TempDir,
    state: Queue,
    staged: protocol::StagedJob,
}

impl Fixture {
    fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let mut state = Queue::new(root.path().join("state"), capacity())?;
        let staged = state.stage()?;
        Ok(Self {
            _root: root,
            state,
            staged,
        })
    }

    fn write_job(&self, config: &str) -> Result<()> {
        std::fs::write(self.staged.dir.join("job.toml"), config)?;
        std::fs::write(self.staged.dir.join("main.py"), "print('hello')\n")?;
        Ok(())
    }

    fn request(&self) -> protocol::SubmitJobOptions {
        protocol::SubmitJobOptions {
            id: self.staged.id,
            cpus: None,
            mem_gb: None,
        }
    }

    fn info(&self) -> protocol::JobInfo {
        self.state.info(self.staged.id).unwrap()
    }

    fn assert_staged(&self) {
        let info = self.info();
        assert_eq!(info.status, protocol::JobStatus::Staging);
        assert_eq!(info.name, self.staged.name);
        assert_eq!(info.priority, 0);
        assert_eq!(info.cpus, None);
        assert_eq!(info.mem_gb, None);
        assert_eq!(info.gpus, 0);
        assert!(self.staged.dir.is_dir());
    }
}

#[test]
fn submit_queues_job_with_settings_from_its_directory() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.write_job(&format!(
        "{}priority = 7\n",
        VALID_CONFIG.replace("gpus = 0", "gpus = 1")
    ))?;
    let request = fixture.request();
    fixture.state.submit(request)?;
    let info = fixture.info();
    assert_eq!(info.id, fixture.staged.id);
    assert_eq!(info.name, "test");
    assert_eq!(info.status, protocol::JobStatus::Queued);
    assert_eq!(info.priority, 7);
    assert_eq!(info.cpus, Some(1));
    assert_eq!(info.mem_gb, Some(2));
    assert_eq!(info.gpus, 1);
    assert!(fixture.staged.dir.join("main.py").is_file());
    Ok(())
}

#[test]
fn submit_overrides_only_the_resources_supplied_on_the_command_line() -> Result<()> {
    for (cpus, mem_gb) in [(Some(4), None), (None, Some(16)), (Some(4), Some(16))] {
        let mut fixture = Fixture::new()?;
        fixture.write_job(VALID_CONFIG)?;
        let mut request = fixture.request();
        request.cpus = cpus;
        request.mem_gb = mem_gb;
        fixture.state.submit(request)?;
        let info = fixture.info();
        assert_eq!(info.cpus, Some(cpus.unwrap_or(1)));
        assert_eq!(info.mem_gb, Some(mem_gb.unwrap_or(2)));
        assert_eq!(info.priority, 0);
        assert_eq!(info.status, protocol::JobStatus::Queued);
    }
    Ok(())
}

#[test]
fn submit_reports_missing_files_and_can_be_retried_after_fixing_them() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let request = fixture.request();
    let error = fixture.state.submit(request.clone()).unwrap_err();
    assert!(error.to_string().contains("job.toml not found"));
    fixture.assert_staged();
    std::fs::write(fixture.staged.dir.join("job.toml"), VALID_CONFIG)?;
    let error = fixture.state.submit(request.clone()).unwrap_err();
    assert!(error.to_string().contains("main.py not found"));
    fixture.assert_staged();
    // A directory called main.py is not an entrypoint.
    let main = fixture.staged.dir.join("main.py");
    std::fs::create_dir(&main)?;
    let error = fixture.state.submit(request.clone()).unwrap_err();
    assert!(error.to_string().contains("regular file"));
    fixture.assert_staged();
    std::fs::remove_dir(main)?;
    fixture.write_job(VALID_CONFIG)?;
    fixture.state.submit(request)?;
    assert_eq!(fixture.info().status, protocol::JobStatus::Queued);
    Ok(())
}

#[test]
fn submit_rejects_invalid_job_files_without_changing_the_job() -> Result<()> {
    for (contents, expected) in [
        ("[resources".to_owned(), "invalid job.toml"),
        (
            VALID_CONFIG.replace("cpus = 1", "cpus = 1\ncpuz = 2"),
            "unknown field",
        ),
        (
            VALID_CONFIG.replace("cpus = 1", "cpus = 0"),
            "resources.cpus",
        ),
        (
            VALID_CONFIG.replace("mem_gb = 2", "mem_gb = 0"),
            "resources.mem_gb",
        ),
        (
            VALID_CONFIG.replace("name = 'test'", "name = '  '"),
            "job.name",
        ),
    ] {
        let mut fixture = Fixture::new()?;
        fixture.write_job(&contents)?;
        let request = fixture.request();
        let error = fixture.state.submit(request).unwrap_err();
        assert!(format!("{error:#}").contains(expected), "{error:#}");
        fixture.assert_staged();
    }
    Ok(())
}

#[test]
fn submit_rejects_zero_resource_overrides_without_changing_the_job() -> Result<()> {
    for (cpus, mem_gb) in [(Some(0), None), (None, Some(0))] {
        let mut fixture = Fixture::new()?;
        fixture.write_job(VALID_CONFIG)?;
        let mut request = fixture.request();
        request.cpus = cpus;
        request.mem_gb = mem_gb;
        assert!(fixture.state.submit(request).is_err());
        fixture.assert_staged();
    }
    Ok(())
}

#[test]
fn submit_rejects_unknown_jobs_and_jobs_that_are_not_staged() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let mut missing = fixture.request();
    missing.id = 0;
    assert!(
        fixture
            .state
            .submit(missing)
            .unwrap_err()
            .to_string()
            .contains("not found")
    );
    fixture.assert_staged();
    for state in [
        JobState::Submitted {
            spec: prepared(),
            phase: Phase::Queued,
        },
        JobState::Submitted {
            spec: prepared(),
            phase: Phase::Cancelled,
        },
        JobState::Submitted {
            spec: prepared(),
            phase: Phase::Finished(Outcome::Exit(0)),
        },
    ] {
        fixture.state.jobs[0].state = state;
        let before = fixture.info();
        let request = fixture.request();
        let error = fixture.state.submit(request).unwrap_err();
        assert!(error.to_string().contains("not staged"));
        assert_eq!(fixture.info().status, before.status);
        assert_eq!(fixture.info().name, before.name);
    }
    Ok(())
}

#[test]
fn cancel_rejects_staged_and_finished_jobs_without_changing_them() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let request = fixture.staged.id;
    assert!(
        fixture
            .state
            .cancel_queued(request)
            .unwrap_err()
            .to_string()
            .contains("is staged")
    );
    fixture.assert_staged();
    fixture.state.jobs[0].state = JobState::Submitted {
        spec: prepared(),
        phase: Phase::Finished(Outcome::Exit(0)),
    };
    assert!(
        fixture
            .state
            .cancel_queued(request)
            .unwrap_err()
            .to_string()
            .contains("already finished")
    );
    assert_eq!(fixture.info().status, protocol::JobStatus::Done);
    assert!(fixture.staged.dir.is_dir());
    Ok(())
}

#[test]
fn cancel_only_affects_the_requested_job_and_preserves_its_files() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.write_job(VALID_CONFIG)?;
    let request = fixture.request();
    fixture.state.submit(request)?;
    let other = fixture.state.stage()?;
    fixture.state.cancel_queued(fixture.staged.id)?;
    let info = fixture.info();
    assert_eq!(info.status, protocol::JobStatus::Cancelled);
    assert_eq!(info.cpus, Some(1));
    assert_eq!(info.mem_gb, Some(2));
    assert!(fixture.staged.dir.join("job.toml").is_file());
    assert!(fixture.staged.dir.join("main.py").is_file());
    assert_eq!(
        fixture.state.info(other.id)?.status,
        protocol::JobStatus::Staging
    );
    Ok(())
}

#[test]
fn cached_completion_replaces_active_row_and_keeps_slots() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.write_job(&VALID_CONFIG.replace("gpus = 0", "gpus = 1"))?;
    let request = fixture.request();
    let state = &mut fixture.state;
    state.submit(request)?;
    let id = fixture.staged.id;
    state.schedule(|_| unreachable!())?;
    let initial = state.status();
    assert_eq!(initial.active_count, 1);
    state.finish(id, Outcome::Exit(0))?;
    assert!(state.jobs.is_empty());
    let done = state.snapshot(Some(initial.history_revision));
    assert_ne!(done.history_revision, initial.history_revision);
    assert_eq!(done.reserved.gpus, 0);
    assert_eq!(done.jobs.len(), 1);
    assert_eq!(done.jobs[0].gpu_slots, [0]);
    assert!(done.jobs[0].timing.finished_ms.is_some());
    let next = state.stage()?;
    let incremental = state.snapshot(Some(done.history_revision));
    assert_eq!(incremental.jobs.len(), 1);
    assert_eq!(incremental.jobs[0].info.id, next.id);
    assert_eq!(state.list().len(), 2);
    Ok(())
}
