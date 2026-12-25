"""Run after cargo build with python3 tests/daemon.py."""
from contextlib import ExitStack
import http.client
import json
import resource
import select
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


def start(root, limit=False, stderr=None):
    proc = subprocess.Popen([binary, "daemon", "--dir", str(Path(root) / "data"), "--cores", "2", "--memory", "4", "--gpus", "2"], stderr=stderr, preexec_fn=limit_files if limit else None)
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
        # Simulate CUDA discovery without changing the job interpreter.
        python = self.root / "python3"
        python.write_text(f"""#!/bin/sh
if [ "$1" = "-I" ]; then
    case "$CUDA_VISIBLE_DEVICES" in
        3,1) echo "{devices[1]},{devices[0]}" ;;
        4,2) echo "insufficient devices" >&2; exit 1 ;;
        *) echo "{devices[0]},{devices[1]}" ;;
    esac
    exit 0
fi
exec "{sys.executable}" "$@"
""")
        python.chmod(0o700)
        self.helper = self.root / "nvidia-smi"
        self.helper.write_text(f"""#!/bin/sh
case "$*" in
    dmon*) echo '#gpu, fb, smutil, smocc, mmaact, dram'
           echo '7, 123, 68, 15, 21, 31' ;;
    *clocks.current.sm*) echo '{devices[1]}, 7, 87, 123, 456, 120, 75, 2100, 6000, 40'
                         echo '{devices[0]}, 4, 53, 200, 456, 90, 62, 1800, 6000, 20' ;;
    *) echo "$$ $*" ;;
esac
exec sleep 30
""")
        self.helper.chmod(0o700)
        self.restart()

    def restart(self, limit=False, stderr=None):
        if hasattr(self, "daemon"):
            stop(self.daemon)
        self.daemon = start(self.root, limit, stderr)
        self.addCleanup(stop, self.daemon)

    @unittest.skipUnless(sys.platform == "linux", "requires Linux CPU topology")
    def test_reserve_physical_cores(self):
        topology = {}
        for cpu in sorted(os.sched_getaffinity(0)):
            path = Path(f"/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list")
            topology.setdefault(path.read_text(), set()).add(cpu)
        cores = list(topology.values())
        if len(cores) < 2:
            self.skipTest("requires at least two physical cores")
        stop(self.daemon)
        args = [binary, "daemon", "--cores", "1024", "--memory", "4", "--reserve-cores"]
        invalid = subprocess.run([*args, str(len(cores))], capture_output=True, timeout=3)
        self.assertNotEqual(invalid.returncode, 0)
        self.assertIn(b"leaves no CPUs", invalid.stderr)
        for reserved, allowed in [
            (min(2, len(cores) - 1), os.sched_getaffinity(0)),
            (1, cores[0] | {max(cores[-1])}),
        ]:
            expected = sorted(allowed.difference(*cores[:reserved]))
            proc = subprocess.Popen([*args, str(reserved)],
                                    preexec_fn=lambda: os.sched_setaffinity(0, allowed))
            try:
                wait_for(lambda: subprocess.run([binary, "ls"], capture_output=True, timeout=2).returncode == 0)
                job, path = submit("""
import os, subprocess, sys
print(sorted(os.sched_getaffinity(0)))
subprocess.run([sys.executable, "-c", "import os; print(sorted(os.sched_getaffinity(0)))"], check=True)
""", cpus=len(expected))
                cli("wait", job)
                self.assertEqual(list(map(json.loads, (path / "log.out").read_text().splitlines())),
                                 [expected, expected])
                self.assertEqual(os.sched_getaffinity(proc.pid), allowed)
                staged = cli("stage")["Stage"]
                folder = Path(staged["dir"])
                (folder / "job.toml").write_bytes((path / "job.toml").read_bytes())
                (folder / "main.py").touch()
                excess = subprocess.run(
                    [binary, "submit", str(staged["id"]), "--cpus", str(len(expected) + 1)],
                    capture_output=True, timeout=3,
                )
                self.assertIn(b"exceeds usable daemon capacity", excess.stderr)
            finally:
                stop(proc)

    def test_manual_holds(self):
        os.environ["CUDA_VISIBLE_DEVICES"] = "3,1"
        self.restart()
        first = cli("hold", "--name", "notebook")["Hold"]
        self.assertEqual(first["status"], "running")
        self.assertEqual(first["cuda_visible_devices"], devices[1])
        self.assertTrue(first["manual"])
        second = cli("hold")["Hold"]
        self.assertEqual(second["cuda_visible_devices"], devices[0])
        pending = cli("hold", "--gpus", 2)["Hold"]
        self.assertEqual(pending["status"], "queued")
        self.assertNotIn("cuda_visible_devices", pending)
        for folder in ("jobs", "records"):
            self.assertFalse(list((self.data / folder).iterdir()))
        self.assertIn(b"Held", subprocess.check_output([binary, "top", "--once"], timeout=3))
        for args in (["hold", "--gpus", "3"], ["hold", "--gpus", "0"],
                     ["cancel", str(first["id"])], ["cancel", str(pending["id"])]):
            self.assertNotEqual(subprocess.run([binary, *args], capture_output=True, timeout=3).returncode, 0)
        with subprocess.Popen([binary, "wait", str(pending["id"])], stdout=subprocess.PIPE) as waiter:
            cli("release", first["id"])
            self.assertEqual(info(pending["id"])["status"], "queued")
            cli("release", second["id"])
            granted = json.loads(waiter.communicate(timeout=3)[0])["Wait"]
            self.assertEqual(granted["cuda_visible_devices"], ",".join(reversed(devices)))
        self.assertEqual(cli("wait", pending["id"])["Wait"], granted)
        job, _ = submit("pass", gpus=1)
        self.assertEqual(info(job)["status"], "queued")
        self.assertNotEqual(subprocess.run([binary, "release", str(job)], capture_output=True, timeout=3).returncode, 0)
        cli("release", pending["id"])
        self.assertEqual(info(pending["id"])["outcome"], "released")
        cli("wait", job)
        cpu = cli("hold", "--cpus", 2, "--memory", 4)["Hold"]
        self.assertEqual(cpu["gpus"], 0)
        self.assertEqual(cli("status")["Status"]["reserved"], dict(cpus=2, mem_gb=4, gpus=0))
        withdrawn = cli("hold", "--cpus", 1)["Hold"]
        cli("release", withdrawn["id"])
        self.assertEqual(info(withdrawn["id"])["status"], "cancelled")
        self.restart()
        self.assertEqual([j["id"] for j in cli("ls")["Ls"]["jobs"]], [job])
        self.assertTrue(info(job)["previous_session"])

    @unittest.skipUnless(sys.platform == "linux", "requires Linux procfs")
    def test_host_metrics_while_idle(self):
        log = self.data / "host.jsonl"
        wait_for(lambda: log.exists() and len(log.read_text().splitlines()) >= 2)
        host = cli("status")["Status"]["host"]
        self.assertEqual(host["gpus"][1]["tensor_active"], 21)
        self.assertEqual(host["gpus"][0]["sm_mhz"], 1800)
        self.assertIsNone(host["gpus"][0]["sm_util"])
        self.assertTrue(0 <= host["cpu_percent"] <= 100)
        self.assertLessEqual(host["memory_bytes"], host["memory_total_bytes"])
        self.assertEqual(len(host["load"]), 3)
        self.assertIn(b"Host ", subprocess.check_output([binary, "top", "--once"], timeout=3))
        self.assertNotIn("GPU-", log.read_text())
        self.assertEqual(json.loads(log.read_text().splitlines()[0])["cpu_percent"], None)
        stop(self.daemon)
        log.unlink()
        log.mkdir()
        self.helper.write_text("#!/bin/sh\nexit 1\n")
        with tempfile.TemporaryFile() as errors:
            self.restart(stderr=errors)
            wait_for(lambda: cli("status")["Status"]["host"] is not None)
            self.assertEqual(cli("status")["Status"]["host"]["gpus"], [None, None])
            job, _ = submit("pass")
            cli("wait", job)
            stop(self.daemon)
            errors.seek(0)
            self.assertIn(b"cannot record samples", errors.read())

    def test_read_only_monitors(self):
        # Custom data directory, job in every stage, and a private launch diagnostic.
        failed, _ = submit("pass", 'python="/private/missing/python"')
        wait_for(lambda: info(failed)["status"] == "failed")
        active, work = submit("import time; time.sleep(30)", cpus=2, gpus=1)
        queued, _ = submit("pass")
        cli("priority", queued, -3)
        cli("stage")
        sample = work / ".rlurmd/metrics.csv"
        wait_for(lambda: sample.exists() and ",sample," in sample.read_text())
        snapshot = cli("status")["Status"]
        self.assertEqual(snapshot["capacity"], {"cpus": 2, "mem_gb": 4, "gpus": 2})
        self.assertEqual(snapshot["reserved"], {"cpus": 2, "mem_gb": 1, "gpus": 1})
        views = {j["id"]: j for j in snapshot["jobs"]}
        self.assertEqual(views[active]["gpu_slots"], [0])
        self.assertIsNone(views[queued]["started_ms"])
        self.assertIsNotNone(views[failed]["finished_ms"])
        terminal = subprocess.check_output([binary, "top", "--once"], text=True, timeout=5)
        self.assertIn("1 running", terminal)
        self.assertLess(terminal.index(str(active)), terminal.index(str(queued)))

        hold = cli("hold")["Hold"]["id"]
        viewer = subprocess.Popen(
            [binary, "web", "--port", "0", "--allow-host", "paul"],
            stdout=subprocess.PIPE, text=True,
        )
        self.addCleanup(viewer.stdout.close)
        self.addCleanup(stop, viewer)
        self.assertTrue(select.select([viewer.stdout], [], [], 3)[0])
        url = viewer.stdout.readline().strip().split()[-1]
        self.assertTrue(url.startswith("http://127.0.0.1:"))
        port = int(url.rstrip("/").rsplit(":", 1)[1])

        def request(path, method="GET", host="127.0.0.1", revision=None):
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=3)
            try:
                headers = {"Host": host}
                if revision is not None:
                    headers["X-Rlurmd-History"] = str(revision)
                conn.request(method, path, headers=headers)
                response = conn.getresponse()
                return response.status, response.read()
            finally:
                conn.close()

        wait_for(lambda: request("/api/status")[0] == 200)
        self.assertIn(b"Job monitor", request("/")[1])
        self.assertEqual(request("/api/status", host="paul:8766")[0], 200)
        if sys.platform == "linux":
            wait_for(lambda: bool(json.loads(request("/api/host")[1])))
            history = request("/api/host")[1]
            self.assertIn(b"memory_total_bytes", history)
            self.assertNotIn(b"GPU-", history)
        self.assertEqual(request("/api/host", "POST")[0], 405)
        self.assertEqual(request("/api/status", host="unrelated.invalid")[0], 403)
        status, body = request("/api/status")
        self.assertEqual(status, 200)
        self.assertNotIn(b"jobs_dir", body)
        self.assertNotIn(b"/private", body)
        self.assertEqual(len(json.loads(body)["jobs"]), 5)
        self.assertNotIn(b"cuda_visible_devices", body)
        self.assertEqual(request(f"/api/jobs/{hold}/metrics")[0], 404)
        status, body = request(f"/api/jobs/{active}/metrics")
        self.assertEqual(status, 200)
        self.assertGreaterEqual(len(json.loads(body)["samples"]), 2)
        for path in (f"/api/jobs/{queued}/metrics", "/api/jobs/0/metrics",
                     f"/api/jobs/{active}/log.out", "/submit", "/cancel", "/api/submit"):
            self.assertEqual(request(path)[0], 404)
        for method in ("POST", "PUT", "PATCH", "DELETE"):
            self.assertEqual(request("/api/status", method)[0], 405)
        self.assertEqual(info(queued)["status"], "queued")
        stop(self.daemon)
        wait_for(lambda: request("/api/status")[0] == 503)
        self.restart()
        wait_for(lambda: request("/api/status")[0] == 200)
        restored = json.loads(request("/api/status")[1])
        jobs = {j["id"]: j for j in restored["jobs"]}
        self.assertEqual(len(jobs), 4)
        self.assertEqual(restored["active_count"], 0)
        revision = restored["history_revision"]
        self.assertEqual(json.loads(request("/api/status", revision=revision)[1])["jobs"], [])
        self.assertEqual(jobs[active]["status"], "cancelled")
        self.assertEqual(jobs[active]["gpu_slots"], [0])
        self.assertEqual(jobs[queued]["status"], "abandoned")
        self.assertTrue(all(j["previous_session"] for j in jobs.values()))
        self.assertNotIn("/private", json.dumps(jobs))
        self.assertEqual(request(f"/api/jobs/{active}/metrics")[0], 200)
        self.assertEqual(request(f"/api/jobs/{queued}/metrics")[0], 404)
        new, _ = submit("pass")
        cli("wait", new)
        wait_for(lambda: len(json.loads(request("/api/status", revision=revision)[1])["jobs"]) == 5)

    def test_reload_history(self):
        job, _ = submit("pass")
        cli("wait", job)
        stop(self.daemon)
        records = self.data / "records"
        record = records / f"{job}.json"
        current = json.loads(record.read_text())
        self.assertTrue(current["submitted_ms"] <= current["started_ms"] <= current["finished_ms"])
        legacy = {k:current[k] for k in ("id","name","status","cpus","mem_gb","gpus","outcome","priority")}
        record.write_text(json.dumps(legacy))
        (records / "42.json").write_text(json.dumps(dict(legacy, id=42, status="running", outcome=None)))
        (records / "43.json").write_text("invalid")
        (records / "44.json").write_text(json.dumps(legacy))
        (records / "45.json").symlink_to(record)
        os.mkfifo(records / "46.json")
        (records / "47.json").write_bytes(b" " * (1024**2+1))
        with tempfile.TemporaryFile() as log:
            self.restart(stderr=log)
            self.assertEqual(info(42)["status"], "interrupted")
            self.assertEqual(cli("wait", job)["Wait"]["status"], "done")
            self.assertEqual(len(cli("ls")["Ls"]["jobs"]), 2)
            self.assertEqual(cli("status")["Status"]["reserved"]["cpus"], 0)
            self.assertFalse((self.data / "jobs/42").exists())
            self.assertEqual(json.loads(record.read_text()), legacy)
            record.unlink()
            self.assertEqual(info(job)["status"], "done")
            stop(self.daemon)
            log.seek(0)
            self.assertEqual(log.read().count(b"skipping invalid history record"), 5)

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
        self.assertEqual(info(first)["status"], "cancelled")
        self.assertEqual(info(second)["status"], "abandoned")
        self.assertEqual(cli("status")["Status"]["reserved"], dict(cpus=0, mem_gb=0, gpus=0))
        (self.data / "records" / f"{second}.tmp").touch()
        cli("submit", second)
        wait_for(lambda: info(second)["status"] == "failed")
        assert info(second)["priority"] == 0
        self.assertEqual(sum(j["id"] == second for j in cli("ls")["Ls"]["jobs"]), 1)
        self.assertFalse(info(second).get("previous_session", False))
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
        os.environ["CUDA_VISIBLE_DEVICES"] = "3,1"
        self.restart()
        job, path = submit("import os; print(os.environ['CUDA_VISIBLE_DEVICES'])", gpus=1)
        cli("wait", job)
        self.assertEqual((path / "log.out").read_text().strip(), devices[1])
    def test_reject_unverified_gpus(self):
        stop(self.daemon)
        for mask, message in [
            ("4,2", "insufficient devices"),
            ("1,2,3", "--gpus exceeds"),
            (",".join(reversed(devices)), "do not match"),
        ]:
            with self.subTest(mask=mask):
                os.environ["CUDA_VISIBLE_DEVICES"] = mask
                count = "3" if mask == "1,2,3" else "2"
                result = subprocess.run(
                    [binary, "daemon", "--cores", "2", "--memory", "4", "--gpus", count],
                    capture_output=True, text=True, timeout=7,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(message, result.stderr)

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
        self.restart(stderr=subprocess.PIPE)
        self.daemon.stderr.close()  # Even logging the storage error will fail.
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

    def test_wait_capacity_leaves_room_for_cancel(self):
        soft, _ = resource.getrlimit(resource.RLIMIT_NOFILE)
        for limited, slots in [(False, 192), (True, 12)]:
            if not limited and 0 < soft < 512:
                continue
            with self.subTest(limited=limited), ExitStack() as stack:
                self.restart(limit=limited)
                job, _ = submit("import time; time.sleep(30)")
                clients = []
                for _ in range(slots + 1):
                    client = stack.enter_context(socket.socket(socket.AF_UNIX))
                    client.settimeout(3)
                    client.connect(self.socket)
                    client.sendall((json.dumps({"Wait": job}) + "\n").encode())
                    clients.append(client)
                ready, _, _ = select.select(clients, [], [], 3)
                self.assertEqual(len(ready), 1)
                rejected = ready[0]
                clients.remove(rejected)
                self.assertIn(b"too many active waits", rejected.recv(4096))
                self.assertEqual(info(job)["status"], "running")
                cli("cancel", job)
                for client in clients:
                    with client.makefile() as stream:
                        self.assertEqual(json.load(stream)["Wait"]["status"], "cancelled")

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

    def test_legacy_metrics_isolate_damaged_rows_and_metadata(self):
        for job in (1, 2):
            directory = self.data / "jobs" / str(job) / ".rlurmd"
            directory.mkdir(parents=True)
            (directory / "metrics.jsonl").write_text(
                "[" * 2000 + "]" * 2000 + "\n" + json.dumps({"job_id": job, "event": "start"}) + "\n"
            )
        (self.data / "records/1.json").write_text("[" * 2000 + "]" * 2000)
        (directory / "metrics.csv").write_text(
            "job_id,unix_ms,elapsed_ms,event,cpu_usec\n2,100,0,done,4\n2,101,1,partial"
        )
        self.assertEqual(self.events(), {1: "start", 2: "done"})

    def test_sample_interval(self):
        for value in ("0", "99", "60001"):
            result = subprocess.run(
                [binary, "daemon", "--memory", "4", "--cores", "1", "--sample-ms", value],
                capture_output=True, timeout=2,
            )
            self.assertIn(b"100 to 60000", result.stderr)

    def test_corrupt_metrics(self):
        first, path = submit("pass")
        second, other = submit("pass")
        cli("wait", first)
        cli("wait", second)
        self.assertFalse((path / ".rlurmd" / "gpu.csv").exists())
        rows_path = path / ".rlurmd" / "metrics.csv"
        with rows_path.open("a") as stream:
            fields = rows_path.read_text().splitlines()[0].split(",")
            stream.write("broken\n42,1,1,done" + "," * (len(fields) - 4) + "\npartial")
        (other / ".rlurmd" / "metrics.csv").write_text("wrong,header\n")
        (self.data / "records" / f"{first}.json").write_text("{")
        self.assertEqual(self.events(), {first: "done"})


if __name__ == "__main__":
    unittest.main()
