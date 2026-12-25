"""Run after cargo build with python3 tests/daemon.py."""
from contextlib import ExitStack
import json
import resource
import signal
import unittest
from unittest.mock import patch
import os
import sys
from pathlib import Path
import socket
import subprocess
import tempfile
import time

binary = "target/debug/rlurmd"


def cli(*args):
    return json.loads(subprocess.check_output([binary, *map(str, args)], timeout=10))


def wait_for(check):
    for _ in range(100):
        if check():
            return
        time.sleep(.05)
    raise AssertionError("timed out")


def limit_files():
    _, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
    resource.setrlimit(resource.RLIMIT_NOFILE, (32, hard))


def start(root, limit=False):
    proc = subprocess.Popen([binary, "daemon", "--dir", str(Path(root) / "data"), "--cores", "2", "--memory", "4", "--gpus", "2"], preexec_fn=limit_files if limit else None)
    try:
        wait_for(lambda: subprocess.run([binary, "ls"], capture_output=True, timeout=2).returncode == 0)
    except Exception:
        stop(proc)
        raise
    return proc


def submit(script, extra="", gpus=0, cpus=1):
    job = cli("stage")["Stage"]
    path = Path(job["dir"])
    (path / "job.toml").write_text(
        f'[resources]\ncpus={cpus}\nmem_gb=1\ngpus={gpus}\n[job]\nname="test"\n' + extra
    )
    (path / "main.py").write_text(script)
    cli("submit", job["id"])
    return job["id"], path


def info(job):
    return next(j for j in cli("ls")["Ls"]["jobs"] if j["id"] == job)


def stop(proc):
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=15)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
            raise


devices = ["GPU-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee", "GPU-12345678-abcd-1234-abcd-123456789abc"]


class DaemonTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(dir="/tmp")
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.data = self.root / "data"
        self.socket = str(self.root / ".rlurmd" / "daemon.sock")
        env = patch.dict(os.environ, HOME=temp.name, CUDA_VISIBLE_DEVICES=",".join(devices),
                         PATH=temp.name + os.pathsep + os.environ["PATH"])
        env.start()
        self.addCleanup(env.stop)
        os.environ.pop("RLURMD_CGROUP_ROOT", None)
        self.helper = self.root / "nvidia-smi"
        self.helper.write_text('#!/bin/sh\necho "$$ $*"\nexec sleep 30\n')
        self.helper.chmod(0o700)
        self.restart()

    def restart(self, limit=False):
        if hasattr(self, "daemon"):
            stop(self.daemon)
        self.daemon = start(self.root, limit)
        self.addCleanup(stop, self.daemon)

    def test_slow_client(self):
        with socket.socket(socket.AF_UNIX) as slow:
            slow.connect(self.socket)
            slow.sendall(b'{"Submit":')
            time.sleep(.05)
            assert json.loads(subprocess.check_output([binary, "ls"],timeout=1))["Ls"]["jobs"] == []

    def test_shutdown_and_resubmit(self):
        first, path = submit("""
import socket
import subprocess, time
child = subprocess.Popen(['sleep', '30'])
print(child.pid)
time.sleep(30)
""", cpus=2)
        assert path.parent == self.root.resolve() / "data" / "jobs"
        wait_for(lambda: (path / "log.out").exists() and (path / "log.out").read_text())
        metrics = path / ".rlurmd" / "metrics.csv"
        wait_for(lambda: len(metrics.read_text().splitlines()) >= 3)
        assert metrics.read_text().startswith("job_id,unix_ms,elapsed_ms,event,cpu_usec,")
        pid = int((path / "log.out").read_text())
        second, out = submit("open('result','w').write('ok')\nraise SystemExit(7)")
        cli("priority", second, -12)
        assert info(second)["priority"] == -12
        cli("priority", second, 9)
        assert info(second)["priority"] == 9
        shutdown_waits = [subprocess.Popen([binary, "wait", str(job)],stdout=subprocess.PIPE,stderr=subprocess.PIPE)
                          for job in (first, second)]
        time.sleep(.15)
        self.daemon.terminate()
        assert self.daemon.wait(timeout=5) == 0
        finished, _ = shutdown_waits[0].communicate(timeout=2)
        assert json.loads(finished)["Wait"]["status"] == "cancelled"
        _, queued_error = shutdown_waits[1].communicate(timeout=2)
        assert b"daemon stopped" in queued_error
        wait_for(lambda: subprocess.run(["ps", "-p", str(pid)], capture_output=True).returncode != 0)
        self.restart()
        assert not cli("ls")["Ls"]["jobs"]
        (self.data / "records" / f"{second}.tmp").touch()
        cli("submit", second)
        wait_for(lambda: info(second)["status"] == "failed")
        assert info(second)["priority"] == 0
        assert json.loads((self.data / "records" / f"{second}.json").read_text())["status"] == "failed"
        assert info(second)["outcome"] == {"exit": 7}
        assert (out / "result").read_text() == "ok"
        bad, _ = submit("", 'python="/missing/python"')
        wait_for(lambda: info(bad)["status"] == "failed")
        assert "launch_error" in info(bad)["outcome"]
        failed = subprocess.run([binary, "wait", str(second)], capture_output=True, timeout=2)
        assert failed.returncode != 0 and json.loads(failed.stdout)["Wait"]["outcome"] == {"exit": 7}
        assert subprocess.run([binary, "wait", "0"],capture_output=True,timeout=2).returncode != 0

        self.assertEqual(self.events(), {first: "cancelled", second: "failed", bad: "launch_error"})

    def events(self):
        report = subprocess.check_output(["python3", "scripts/metrics.py", str(self.data)], timeout=5)
        return {row["job_id"]: row["event"] for row in map(json.loads, report.splitlines())}

    def test_concurrent_wait_and_cancel(self):
        long_job, _ = submit("import time; time.sleep(30)")
        peer, peer_dir = submit("import time; print('running'); time.sleep(30)")
        wait_for(lambda: (peer_dir / "log.out").exists() and (peer_dir / "log.out").read_text())
        assert info(long_job)["status"] == info(peer)["status"] == "running"
        queued, _ = submit("print('ready')")
        listeners = [subprocess.Popen([binary,"wait",str(job)], stdout=subprocess.PIPE,stderr=subprocess.PIPE)
                     for job in (long_job, queued, queued)]
        assert all(p.poll() is None for p in listeners)
        assert info(queued)["status"] == "queued"
        cli("cancel", long_job)
        for index, listener in enumerate(listeners):
            stdout, _ = listener.communicate(timeout=5)
            assert json.loads(stdout)["Wait"]["status"] == ("cancelled" if index == 0 else "done")
            assert (listener.returncode == 0) == (index > 0)
        assert cli("wait", queued)["Wait"]["status"] == "done"
        assert info(long_job)["status"] == "cancelled"
        assert info(peer)["status"] == "running"
        cli("cancel", "test")

        self.assertEqual(self.events(), {long_job: "cancelled", peer: "cancelled", queued: "done"})

    def test_cuda_ordinals(self):
        # Stand in for the CUDA driver probe while preserving the job interpreter.
        python = self.root / "python3"
        python.write_text(f"""#!/bin/sh
if [ "$1" = "-I" ]; then
    [ "$CUDA_VISIBLE_DEVICES" = "3,1" ] || exit 1
    echo "{devices[1]},{devices[0]}"
    exit 0
fi
exec "{sys.executable}" "$@"
""")
        python.chmod(0o700)
        os.environ["CUDA_VISIBLE_DEVICES"] = "3,1"
        self.restart()
        job, path = submit("import os; print(os.environ['CUDA_VISIBLE_DEVICES'])", gpus=1)
        cli("wait", job)
        self.assertEqual((path / "log.out").read_text().strip(), devices[1])
        os.environ["CUDA_VISIBLE_DEVICES"] = "4,2"
        self.restart()
        job, path = submit("import os; print(os.environ['CUDA_VISIBLE_DEVICES'])", gpus=1)
        cli("wait", job)
        self.assertEqual((path / "log.out").read_text().strip(), "4")
        self.assertFalse((path / ".rlurmd" / "gpu.csv").exists())

    def test_gpu_helpers(self):
        gpu_script = "import os,time; print(os.environ['CUDA_VISIBLE_DEVICES']); time.sleep(30)"
        gpu_job, gpu_dir = submit(gpu_script, gpus=1)
        gpu_peer, other_dir = submit(gpu_script, gpus=1)
        for device, directory in zip(devices, (gpu_dir, other_dir)):
            log = directory / "log.out"
            wait_for(lambda: log.exists() and log.read_text().strip() == str(device))
            gpu_log = directory / ".rlurmd" / "gpu.csv"
            wait_for(lambda: gpu_log.exists() and gpu_log.read_text())
            assert gpu_log.read_text().split()[1:3] == ["-i", str(device)]
        output = gpu_dir / ".rlurmd" / "gpu.csv"
        wait_for(lambda: output.exists() and output.read_text())
        args = output.read_text().split()
        assert args[1:3] == ["-i", devices[0]] and args[-1] == "1000"
        cli("cancel", gpu_job)
        assert subprocess.run(["ps", "-p", args[0]], capture_output=True).returncode != 0
        cli("cancel", gpu_peer)
        self.helper.write_text("#!/bin/sh\nexit 1\n")
        fallback, _ = submit("print('ok')", gpus=1)
        wait_for(lambda: info(fallback)["status"] == "done")

        self.assertEqual(self.events(), {gpu_job: "cancelled", gpu_peer: "cancelled", fallback: "done"})

    def test_unsafe_files(self):
        os.mkfifo(self.data / "records" / "42.json")
        self.assertNotEqual(subprocess.run([binary, "submit", "42"], timeout=2, capture_output=True).returncode, 0)
        unsafe_job = cli("stage")["Stage"]
        folder = Path(unsafe_job["dir"])
        os.mkfifo(folder / "job.toml")
        assert subprocess.run([binary, "submit", str(unsafe_job["id"])], timeout=2, capture_output=True).returncode != 0
        (folder / "job.toml").unlink()
        (folder / "job.toml").write_text('[resources]\ncpus=1\nmem_gb=1\ngpus=0\n[job]\nname="test"')
        (folder / "main.py").write_text("raise SystemExit(3)")
        (folder / "log.out").symlink_to("main.py")
        cli("submit", unsafe_job["id"])
        wait_for(lambda: info(unsafe_job["id"])["status"] == "failed")
        assert (folder / "main.py").read_text() == "raise SystemExit(3)"

    def test_failed_record_write(self):
        survivor, _ = submit("import time; time.sleep(30)")
        # Force the record write to fail only after the process has started.
        final, work = submit("""
from pathlib import Path
import time
while not Path("finish").exists():
    time.sleep(.02)
""")
        wait_for(lambda: info(final)["status"] == "running")
        record = self.data / "records" / f"{final}.json"
        record.unlink()
        record.mkdir()
        (work / "finish").touch()
        assert cli("wait", final)["Wait"]["status"] == "done"
        assert info(survivor)["status"] == "running"
        cli("cancel", survivor)
        rows = (work / ".rlurmd" / "metrics.csv").read_text().splitlines()
        assert ",done," in rows[-1]

    def test_accept_under_file_pressure(self):
        self.restart(limit=True)
        job, _ = submit("import time; time.sleep(30)")
        with ExitStack() as stack:
            for _ in range(32):
                client = stack.enter_context(socket.socket(socket.AF_UNIX))
                client.settimeout(1)
                client.connect(self.socket)
            time.sleep(.25)
        self.assertEqual(info(job)["status"], "running")
        cli("cancel", job)

    def test_sampler_crash(self):
        job, path = submit("import time; time.sleep(30)")
        metrics = path / ".rlurmd" / "metrics.csv"
        wait_for(lambda: metrics.exists() and metrics.read_text())
        processes = subprocess.check_output(["ps", "-ax", "-o", "pid=,ppid=,command="], text=True, timeout=3)
        sampler, = [int(line.split()[0]) for line in processes.splitlines()
                    if f"__sample {job}" in line and int(line.split()[1]) == self.daemon.pid]
        os.kill(sampler, signal.SIGKILL)
        self.assertEqual(info(job)["status"], "running")
        cli("cancel", job)
        self.assertEqual(info(job)["status"], "cancelled")

    def test_revalidate_queued_script(self):
        busy, _ = submit("import time; time.sleep(30)", cpus=2)
        job, path = submit("print('never')")
        script = path / "main.py"
        script.unlink()
        os.mkfifo(script)
        cli("cancel", busy)
        wait_for(lambda: info(job)["status"] == "failed")
        self.assertIn("launch_error", info(job)["outcome"])

    def test_corrupt_metrics(self):
        first, path = submit("pass")
        second, other = submit("pass")
        cli("wait", first)
        cli("wait", second)
        self.assertFalse((path / ".rlurmd" / "gpu.csv").exists())
        with (path / ".rlurmd" / "metrics.csv").open("a") as stream:
            stream.write("broken\n42,1,1,done,,,,,,\npartial")
        (other / ".rlurmd" / "metrics.csv").write_text("wrong,header\n")
        (self.data / "records" / f"{first}.json").write_text("{")
        self.assertEqual(self.events(), {first: "done"})


if __name__ == "__main__":
    unittest.main()
