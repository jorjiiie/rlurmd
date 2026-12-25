use std::{
    fs, io,
    os::unix::net::UnixDatagram,
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
};

use super::{job::Launch, scheduler::Resources};
use anyhow::{Context, ensure};
use std::io::Write;

#[derive(Default)]
pub struct CgroupOptions {
    pub delegated: bool,
    pub memory: bool,
    pub cpu: bool,
    pub pids: Option<usize>,
}

pub(super) struct Groups {
    root: Option<PathBuf>,
    options: CgroupOptions,
}

fn set(path: &Path, name: &str, value: &str) -> anyhow::Result<()> {
    let file = path.join(name);
    fs::OpenOptions::new()
        .write(true)
        .open(&file)
        .and_then(|mut f| f.write_all(value.as_bytes()))
        .with_context(|| format!("setting {} to {value}", file.display()))
}

impl CgroupOptions {
    fn required(&self) -> bool {
        self.delegated || self.memory || self.cpu || self.pids.is_some()
    }

    fn check(&self, controllers: &str) -> anyhow::Result<()> {
        for (name, needed) in [
            ("memory", self.memory),
            ("cpu", self.cpu),
            ("pids", self.pids.is_some()),
        ] {
            ensure!(
                !needed || controllers.split_whitespace().any(|c| c == name),
                "cgroup controller '{name}' must be delegated and enabled for this limit"
            );
        }
        Ok(())
    }

    pub(super) fn setup(self) -> anyhow::Result<Groups> {
        ensure!(self.pids != Some(0), "--pids-limit must be positive");
        let mut root = std::env::var_os("RLURMD_CGROUP_ROOT").map(PathBuf::from);
        if self.required() {
            ensure!(
                cfg!(target_os = "linux"),
                "cgroup enforcement requires Linux"
            );
            if self.delegated {
                ensure!(root.is_none(), "choose --delegated or RLURMD_CGROUP_ROOT");
                root = Some(self.delegate()?);
            }
            let path = root
                .as_ref()
                .context("limits require --delegated or RLURMD_CGROUP_ROOT")?;
            self.check(
                &fs::read_to_string(path.join("cgroup.subtree_control"))
                    .context("reading enabled cgroup v2 controllers")?,
            )?;
        } else if !cfg!(target_os = "linux") {
            root = None;
        }
        Ok(Groups {
            root,
            options: self,
        })
    }

    // Older systemd versions don't support DelegateSubgroup. Move only this
    // daemon into a leaf before enabling controllers on its dedicated unit.
    fn delegate(&self) -> anyhow::Result<PathBuf> {
        let membership = fs::read_to_string("/proc/self/cgroup")?;
        let relative = membership
            .lines()
            .find_map(|line| line.strip_prefix("0::/"))
            .context("expected a unified cgroup v2 hierarchy")?;
        ensure!(
            !relative.is_empty()
                && relative
                    .split('/')
                    .all(|part| part != ".." && !part.is_empty()),
            "expected a dedicated non-root cgroup"
        );
        let root = Path::new("/sys/fs/cgroup").join(relative);
        let members = fs::read_to_string(root.join("cgroup.procs"))?;
        ensure!(
            members.trim() == std::process::id().to_string(),
            "--delegated requires a dedicated service with no other processes"
        );
        let available = fs::read_to_string(root.join("cgroup.controllers"))?;
        self.check(&available)?;
        let manager = root.join("rlurmd-manager");
        fs::create_dir(&manager).context("creating daemon cgroup (use Delegate=yes)")?;
        set(&manager, "cgroup.procs", "0")?;
        let enable = available
            .split_whitespace()
            .filter(|c| matches!(*c, "cpu" | "memory" | "io" | "pids"))
            .map(|c| format!("+{c}"))
            .collect::<Vec<_>>()
            .join(" ");
        if !enable.is_empty() {
            set(&root, "cgroup.subtree_control", &enable)?;
        }
        Ok(root)
    }

    fn apply(&self, path: &Path, resources: Resources) -> anyhow::Result<()> {
        if self.memory {
            let bytes = resources
                .mem_gb
                .checked_mul(1 << 30)
                .context("memory limit overflow")?;
            set(path, "memory.max", &bytes.to_string())?;
            set(path, "memory.oom.group", "1")?;
        }
        if self.cpu {
            let quota = resources
                .cpus
                .checked_mul(100_000)
                .context("CPU quota overflow")?;
            set(path, "cpu.max", &format!("{quota} 100000"))?;
        }
        if let Some(pids) = self.pids {
            set(path, "pids.max", &pids.to_string())?;
        }
        Ok(())
    }
}

impl Groups {
    pub(super) fn prepare(
        &self,
        job: &Launch,
        command: &mut Command,
    ) -> anyhow::Result<Option<Pending>> {
        let Some(root) = &self.root else {
            return Ok(None);
        };
        match Pending::attach(root, job, command, &self.options) {
            Ok(pending) => Ok(Some(pending)),
            Err(e) if self.options.required() => Err(e.context("preparing job cgroup")),
            Err(e) => {
                warn!("job {}: cgroup unavailable: {e:#}", job.id);
                Ok(None)
            }
        }
    }
}

pub(super) struct Group(PathBuf);

// Spawn completes after pre_exec. A one-byte acknowledgement distinguishes
// an attached child from a successful launch without accounting.
pub(super) struct Pending(Group, Option<UnixDatagram>);

fn join_before_exec(
    command: &mut Command,
    procs: fs::File,
    required: bool,
) -> io::Result<Option<UnixDatagram>> {
    if required {
        // A successful spawn proves migration succeeded. Never exec without
        // limits, and don't spend two extra descriptors on an acknowledgement.
        unsafe {
            command.pre_exec(move || {
                if libc::write(procs.as_raw_fd(), b"0".as_ptr().cast(), 1) != 1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        return Ok(None);
    }
    let (parent, child) = UnixDatagram::pair()?;
    parent.set_nonblocking(true)?;
    // Only async-signal-safe operations are allowed between fork and exec.
    unsafe {
        command.pre_exec(move || {
            if libc::write(procs.as_raw_fd(), b"0".as_ptr().cast(), 1) == 1 {
                libc::write(child.as_raw_fd(), b"1".as_ptr().cast(), 1);
            }
            Ok(())
        });
    }
    Ok(Some(parent))
}

impl Pending {
    fn attach(
        root: &Path,
        job: &Launch,
        command: &mut Command,
        options: &CgroupOptions,
    ) -> anyhow::Result<Self> {
        let id = job.id;
        let path = root.join(format!("rlurmd-{id}"));
        fs::create_dir(&path)?;
        let group = Group(path);
        options.apply(&group.0, job.resources)?;
        let procs = fs::OpenOptions::new()
            .write(true)
            .open(group.0.join("cgroup.procs"))?;
        Ok(Self(
            group,
            join_before_exec(command, procs, options.required())?,
        ))
    }
    pub fn confirm(self) -> Option<Group> {
        if self.1.is_none_or(|ack| matches!(ack.recv(&mut [0]), Ok(1))) {
            Some(self.0)
        } else {
            warn!(
                "could not confirm migration to {}, omitting cgroup metrics",
                self.0.0.display()
            );
            None
        }
    }
}

impl Group {
    // A detached worker can leave the process group but remain in the cgroup.
    pub async fn drain(&self) -> io::Result<()> {
        let events = self.0.join("cgroup.events");
        let mut killed = false;
        loop {
            let data = fs::read_to_string(&events)?;
            if data.lines().any(|line| line == "populated 0") {
                return Ok(());
            }
            if !killed {
                // Older kernels may lack cgroup.kill. Still verify emptiness.
                if let Ok(mut kill) = fs::OpenOptions::new()
                    .write(true)
                    .open(self.0.join("cgroup.kill"))
                {
                    std::io::Write::write_all(&mut kill, b"1")?;
                }
                killed = true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_dir(&self.0) {
            warn!("removing {}: {e}", self.0.display());
        }
    }
}

#[test]
fn denied_migration_does_not_prevent_exec() -> io::Result<()> {
    for writable in [false, true] {
        let root = tempfile::tempdir()?;
        let mut cmd = Command::new("/usr/bin/true");
        let file = fs::OpenOptions::new()
            .read(true)
            .write(writable)
            .open("/dev/null")?;
        let pending = Pending(
            Group(root.path().into()),
            join_before_exec(&mut cmd, file, false)?,
        );
        assert!(cmd.status()?.success());
        assert_eq!(pending.confirm().is_some(), writable);
    }
    Ok(())
}

#[test]
fn required_migration_failure_prevents_exec() -> io::Result<()> {
    let mut cmd = Command::new("/usr/bin/true");
    join_before_exec(&mut cmd, fs::File::open("/dev/null")?, true)?;
    assert_eq!(cmd.status().unwrap_err().raw_os_error(), Some(libc::EBADF));
    Ok(())
}

#[test]
fn limits_follow_effective_resources() -> anyhow::Result<()> {
    let options = CgroupOptions {
        memory: true,
        cpu: true,
        pids: Some(32),
        ..Default::default()
    };
    assert!(options.check("memory pids").is_err());
    options.check("cpu memory pids")?;
    let dir = tempfile::tempdir()?;
    let path = dir.path();
    let expected = [
        ("cpu.max", "300000 100000"),
        ("memory.max", "2147483648"),
        ("memory.oom.group", "1"),
        ("pids.max", "32"),
    ];
    let resources = Resources {
        cpus: 3,
        mem_gb: 2,
        gpus: 0,
    };
    assert!(options.apply(path, resources).is_err());
    for (key, _) in expected {
        fs::File::create(path.join(key))?;
    }
    options.apply(path, resources)?;
    for (key, value) in expected {
        assert_eq!(fs::read_to_string(path.join(key))?, value);
    }
    Ok(())
}
