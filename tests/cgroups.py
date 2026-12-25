"""Opt-in Linux integration test. Requires systemd --user with memory and pids delegation."""
import csv
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
import uuid
from unittest.mock import patch

from daemon import binary, cli, submit, wait_for


class CgroupTest(unittest.TestCase):
    def test_delegated_job(self):
        with tempfile.TemporaryDirectory(dir="/tmp") as home, patch.dict(os.environ, HOME=home):
            unit = "rlurmd-test-" + uuid.uuid4().hex
            subprocess.run([
                "systemd-run", "--user", "--collect", "--unit", unit, "-p", "Delegate=yes", "-p", "KillMode=mixed",
                "--setenv=HOME=" + home, str(Path(binary).resolve()), "daemon",
                "--cores", "2", "--memory", "4", "--delegated", "--enforce-memory",
                "--pids-limit", "8", "--sample-ms", "100",
            ], check=True)
            try:
                wait_for(lambda: subprocess.run([binary, "ls"], capture_output=True, timeout=2).returncode == 0)
                limited, work = submit("""
import subprocess
children = []
try:
    for _ in range(8):
        children.append(subprocess.Popen(["sleep", "10"]))
except BlockingIOError:
    assert len(children) == 7
else:
    raise AssertionError("pids.max not enforced")
finally:
    for child in children:
        child.kill()
        child.wait()
""")
                cli("wait", limited)
                with (work / ".rlurmd/metrics.csv").open() as stream:
                    self.assertGreater(int(list(csv.DictReader(stream))[-1]["pids_limit_hits"]), 0)
                job, path = submit("""
from pathlib import Path
import subprocess, time
group = Path("/sys/fs/cgroup") / Path("/proc/self/cgroup").read_text().strip().split("::/")[1]
worker = subprocess.Popen(["sleep", "20"], start_new_session=True)
print(group, worker.pid)
time.sleep(20)
""")
                log = path / "log.out"
                wait_for(lambda: log.exists() and log.read_text())
                directory, pid = log.read_text().split()
                group = Path(directory)
                self.assertEqual(group.name, f"rlurmd-{job}")
                self.assertEqual((group / "memory.max").read_text().strip(), str(1 << 30))
                self.assertEqual((group / "memory.oom.group").read_text().strip(), "1")
                self.assertEqual((group / "pids.max").read_text().strip(), "8")
                self.assertIn(pid, (group / "cgroup.procs").read_text().split())
                metrics = path / ".rlurmd/metrics.csv"
                wait_for(lambda: metrics.exists() and metrics.read_text().count(",sample,") >= 3)
                cli("cancel", job)
                self.assertFalse(group.exists())
                wait_for(lambda: not Path("/proc", pid).exists())
                with (path / ".rlurmd/metrics.csv").open() as stream:
                    rows = list(csv.DictReader(stream))
                    last = rows[-1]
                self.assertEqual(rows[0]["event"], "start")
                self.assertLess(int(rows[3]["elapsed_ms"]), 2000)
                self.assertGreater(int(last["cpu_user_usec"]) + int(last["cpu_system_usec"]), 0)
                self.assertGreater(int(rows[1]["anon_bytes"]), 0)
                self.assertGreaterEqual(int(last["major_faults"]), 0)
                self.assertEqual(last["event"], "cancelled")
                self.assertGreater(int(last["cpu_usec"]), 0)
                self.assertGreater(int(last["peak_memory_bytes"]), 0)
            finally:
                subprocess.run(["systemctl", "--user", "stop", unit], check=False)


if __name__ == "__main__":
    unittest.main()
