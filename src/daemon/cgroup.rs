use std::{
    fs, io,
    os::unix::net::UnixDatagram,
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
};

pub(super) struct Group(PathBuf);

// Spawn completes after pre_exec. A one-byte acknowledgement distinguishes
// an attached child from a successful launch without accounting.
pub(super) struct Pending(Group, UnixDatagram);

fn join_before_exec(command: &mut Command, procs: fs::File) -> io::Result<UnixDatagram> {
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
    Ok(parent)
}

impl Pending {
    pub fn attach(root: &Path, id: u64, command: &mut Command) -> io::Result<Self> {
        let path = root.join(format!("rlurmd-{id}"));
        fs::create_dir(&path)?;
        let group = Group(path);
        let procs = fs::OpenOptions::new()
            .write(true)
            .open(group.0.join("cgroup.procs"))?;
        Ok(Self(group, join_before_exec(command, procs)?))
    }
    pub fn confirm(self) -> Option<Group> {
        if matches!(self.1.recv(&mut [0]), Ok(1)) {
            Some(self.0)
        } else {
            eprintln!(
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
            eprintln!("removing {}: {e}", self.0.display());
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
        let pending = Pending(Group(root.path().into()), join_before_exec(&mut cmd, file)?);
        assert!(cmd.status()?.success());
        assert_eq!(pending.confirm().is_some(), writable);
    }
    Ok(())
}
