# Writing a job for rlurmd

**One job is one foreground Python program.** It can run your code directly
or launch any executable. The daemon treats the exit of `main.py` as the end
of the job and stops remaining workers, even if the exit code was zero.

## Submit a job

Run `rlurmd stage`. In the returned `Stage.dir`, create two regular files.

**`job.toml`**

```toml
[resources]
cpus = 2
mem_gb = 4
gpus = 0

[job]
name = "example"
# python = "/absolute/path/to/venv/bin/python"
# priority = 0
```

**`main.py`**

```python
from pathlib import Path
import subprocess
import sys

# Replace this command with your own program, or do the work here.
result = subprocess.run(
    [sys.executable, "-c", "print(6 * 7)"],
    check=True, stdout=subprocess.PIPE, text=True,
)
if result.stdout.strip() != "42":
    raise ValueError("unexpected result")
Path("result.txt").write_text(result.stdout)
```

Run `rlurmd submit ID`, then `rlurmd wait ID` using the numeric `Stage.id`.
Submission means accepted. Check the exit status of `wait` for success and
its JSON `Wait.outcome` for details. Use `rlurmd cancel ID` to stop a job.

## What your program can rely on

- The daemon runs `python3 -u main.py` from the job directory unless you
  choose another interpreter. Standard input reads EOF.
  Standard output and errors go to `log.out` and `log.err`.
- Relative paths resolve in that directory. Use absolute paths for external
  inputs and outputs. You choose the experiment layout.
- CPU and RAM requests reserve capacity. Enforcement depends on daemon
  settings. GPU visibility is set through `CUDA_VISIBLE_DEVICES`.

## What your program owns

- **Finish before exiting.** Wait for subprocesses, collect worker results,
  check failures and finish writes. Exit zero only on success. Let errors
  propagate. Detached processes and background services are unsupported.
- **Expect abrupt cancellation.** Cleanup handlers may never run. For
  important outputs, write a temporary file, validate it, then rename it
  on the same filesystem. Use a fresh output path for each attempt.
- **Respect the allocation.** Request positive CPU and memory counts and
  zero or more GPUs. Size thread pools accordingly and keep the GPU mask.
- **Leave scheduler files alone.** Keep inputs stable after submission.
  Leave `log.out`, `log.err` and `.rlurmd/` to the daemon. Stage a new job
  for each new run.

Jobs run as the daemon user. Only submit trusted code.
