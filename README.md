# rlurmd 

dec 2026: slop warning, I think I wanted this to be useful more than I wanted to learn rust so that's the state of the project.

slurmd, but uh rlurmd

Single-node scheduler for concurrent compute jobs.

Support for CPU/RAM/GPU resource management for scripts, and tbd the rest of the features

Not built for human usage, since it's basically for Claude to not mess up running experiments

This is as much a tool as a learning exercise for me to finally do something with rust lol

yes i know d is for daemon and not cli but i'm lazy to split out the commands

## Running the daemon

```sh
rlurmd daemon --dir /data/rlurmd --cores 16 --memory 64 --gpus 1
```

Use a dedicated directory writable only by the scheduler user. Relative paths
resolve from the daemon's launch directory. Without `--dir`, the daemon uses
`STATE_DIRECTORY` if set, then `~/.rlurmd`. The Unix socket and lock always
live in private `~/.rlurmd`, so clients can run from any directory.

The daemon uses a single-threaded Tokio runtime. Socket clients can connect
concurrently while each experiment runs in its own process group. Restart
the daemon when upgrading the CLI. Job IDs in JSON requests are numbers.
Cancellation also accepts a name unique among queued and running jobs.
The CLI treats numeric names as IDs. Each socket connection
carries one newline-terminated JSON request. Keep the write side open until
the daemon sends its JSON reply and closes the connection.

## Manual reservations

Use a hold for work you launch yourself, such as a notebook.

```sh
rlurmd hold --name notebook          # defaults to one GPU
rlurmd wait ID                       # replace ID with Hold.id
# Set CUDA_VISIBLE_DEVICES to Wait.cuda_visible_devices for your process.
# After the process and its workers have stopped:
rlurmd release ID
```

`hold` returns immediately with an ID. A `queued` request has no devices
yet. A `running` hold has been granted. Only start work after a grant.
`wait` succeeds immediately for an existing grant and exits nonzero if the
hold was withdrawn or released. Disconnecting leaves the request in place.
Use `ls` to recover the ID and assigned GPU UUIDs. `release` also withdraws
a queued request.

Specify any combination of `--gpus N`, `--cpus N` and `--memory GiB`.
With a CPU or memory request, GPUs default to zero. Holds share normal
scheduling priority and FIFO rules. Use `priority ID VALUE` while queued.
They reserve scheduler capacity only. No process, cgroup, job directory
or metrics are created. You manage the external process and its limits.

Holds last until release or daemon shutdown. **Restarting clears all holds**
and external processes may still be using those GPUs. Stop external work
before restarting or reserve its devices again before submitting jobs.

## Watching jobs

Build with `cargo build --release` and use the same binary for the daemon
and viewers. Restart an older daemon when idle to pick up the new status
request. Restarting cancels running jobs.

```sh
./target/release/rlurmd top
./target/release/rlurmd top --once
./target/release/rlurmd status
./target/release/rlurmd web --port 8766
```

`top` refreshes once a second. Scroll with the arrows or Page Up / Page
Down and press `q` to quit. Piping its output prints one snapshot.
`status` prints JSON for the scheduler and retained jobs, including timestamps in Unix
milliseconds. Reserved totals include quarantined resources. GPU slot
numbers refer to the scheduler pool.

`./scripts/start-local.sh` starts the scheduler and dashboard together as
transient systemd user services. Set `RLURMD_WEB_PORT` to change the default
port of 8766. Neither service starts at boot. Use `systemctl --user stop rlurmd`
to stop both or `systemctl --user restart rlurmd-web` to reload just the viewer
after rebuilding. If the scheduler is already running alone, run `rlurmd web`
separately to view it without interrupting jobs.

Open [the local dashboard](http://127.0.0.1:8766/) while `web` runs.
Search by name or ID, filter by state, sort the queue and select a job to
see dates, outcome, metrics, stdout, stderr and directory listings.
Select a host usage reading to inspect system or GPU graphs.
Capacity bars show reservations.
Charts show measurements where available. CPU and memory charts require
cgroup accounting. GPU measurements cover the entire device.

Both viewers are independent clients. Stopping them leaves jobs running.
The dashboard exposes read-only current and historical data, including
job names, filenames and log contents, to anyone who can reach it. It has no authentication or job
controls. It listens only on IPv4 loopback. For reverse proxy use and
API details see [frontend/README.md](frontend/README.md).

## Running an experiment

See the [job author guide](JOB-SPEC.md) for the execution contract and a
working example. See [potential issues](potential-issues.md) for known failures
and limitations.

1. Run `rlurmd stage` to get a numeric ID and an absolute job directory.
2. Write [job.toml](examples/job.toml) and `main.py` there. Optionally set
   `python` under `[job]` to an absolute interpreter path. The default is `python3`.
3. Run `rlurmd submit ID`. Python runs in the job directory.
4. Use `rlurmd ls` for active jobs and history, `rlurmd priority ID VALUE` to edit
   queued priority (for example, `rlurmd priority 42 -10`), and `rlurmd cancel ID` to cancel queued or running jobs.

Relative paths in `main.py` resolve inside the job directory, alongside
`log.out`, `log.err` and `.rlurmd/`. To keep experiment outputs elsewhere,
use absolute paths in the script. The caller chooses how to organize them.

The scheduler starts as many jobs as fit the configured CPU, RAM and GPU
capacity. Among jobs that fit, higher priority wins and submission order
breaks ties. A smaller job can pass one waiting for more capacity, so a
steady stream of small jobs can delay a large one. Running jobs keep their
reservations through cancellation until their runner finishes cleanup.

For example, with 8 cores, 32 GB and 2 GPUs, two jobs requesting 4 cores,
16 GB and 1 GPU each can run together. Each gets a distinct device via
`CUDA_VISIBLE_DEVICES`. By default, CPU and RAM requests are reservations
that jobs can exceed. Linux can enforce them with the flags below.
The daemon rejects requests above usable capacity.

For whole NVIDIA GPUs, the daemon uses the first `--gpus` entries in its
inherited `CUDA_VISIBLE_DEVICES` mask. Use distinct numeric ordinals or
full `GPU-...` UUIDs. With no mask the daemon starts at CUDA ordinal zero.
When `--gpus` is positive, a short-lived `python3` helper verifies the
visible count and device UUIDs with the CUDA driver at startup. The daemon
refuses to start if the probe fails, too few GPUs are visible, or the
requested UUIDs disagree with CUDA. Jobs receive verified UUIDs because
CUDA and nvidia-smi can disagree about device numbering. With `--gpus 0`
(the default), startup skips the probe. CPU-only jobs get an empty mask.
Jobs run as the daemon user and can override their own environment. Only
run trusted code.

## Waiting for a job

Run `rlurmd wait ID` after submission to block until the job finishes or
is cancelled. It prints the final job record under the JSON key `Wait`.
The command exits zero on success and nonzero on failure or cancellation.
The job's own exit code or signal is in `Wait.outcome`.

Finished jobs still in history return immediately. Unknown and unsubmitted IDs
return an error. Waits belong to the current daemon session. Disconnecting
a waiter leaves the job running.

The daemon handles up to 256 simultaneous connections. Each uses one file
descriptor. The connection limit drops to half the daemon's soft open-file
limit if that is lower. Up to three quarters of the connection slots (192
by default on hosts with at least 512 descriptors) can hold active waits.
This leaves room for commands like `cancel` and `ls`. Excess waits receive
an error. Jobs and monitoring helpers also consume descriptors.

## Lifecycle

Jobs move from staging to queued to running. A launch error finishes the job
with a diagnostic. A running job finishes with an exit code or signal.
The runner stops remaining workers when `main.py` exits, even on success.
Wait for required workers and check their results before exiting zero.
Queued and running jobs can also become cancelled.
Cancellation kills the job's process group. With a delegated Linux cgroup
the runner also checks for remaining workers and uses `cgroup.kill` when
available. Without a cgroup, detached workers can escape cancellation.
The runner allows up to five seconds each to reap a cancelled process and
verify that its workers have exited. If cleanup cannot be confirmed, the
job fails and its resources stay reserved until restart. Queued jobs that
can no longer fit fail with `capacity_lost`, waking their waiters. Jobs that
fit the remaining capacity continue.

SIGINT and SIGTERM stop the daemon and cancel all running jobs. A hard crash
can leave processes behind, including GPU monitors. Check for surviving
workers before restarting. The next session starts with an empty run queue and assumes
all configured devices are available. Each
`records/ID.json` holds the last successfully recorded status. Writes are best effort.
A storage error can leave this record missing or stale. The live queue and
wait notifications still reflect the in-memory state. For a previously staged
or queued job, run `rlurmd submit ID` again. This reads the current files
and discards previous CLI overrides and priority edits.

## Job history

`ls`, `status`, `top` and the dashboard combine live jobs with a single
history cache. Startup reads `records/ID.json` into the cache. Completed,
failed and cancelled jobs enter it directly as they leave the live queue.
Quarantined jobs stay live until shutdown because they still own resources.
Holds are session-only. No historical job starts or reserves resources.

The cache has an estimated **50 MiB metadata budget**. Startup orders
records by file modification time and skips unreadable or invalid records
with a warning. Live completions enter as the newest items. Eviction drops
the oldest cached entries and leaves every file on disk. The budget excludes
live jobs, response buffers and allocator overhead. Detailed measurements
stay in the job directory and are read only when requested.

If a final record write fails, the daemon remembers the job ID until
shutdown to prevent resubmission from a stale record, even after eviction.
After a restart, only the last successful disk record is available.

Prior records appear with `previous_session: true`. A last recorded state of
`running` appears as `interrupted`, and `queued` appears as `abandoned`.
These labels describe what the daemon last knew. They do not prove that a
process exited. Old staging and queued records remain available for explicit
submission. Resubmitting replaces the cached row with the live job of the
same ID. The original record stays unchanged until submission succeeds.
Older records without timestamps can still appear and their missing times
remain unknown. To list just this session, use
`rlurmd ls | jq '.Ls.jobs[] | select(.previous_session != true)'`.

## Keeping physical cores available on Linux

```sh
rlurmd daemon --cores 16 --reserve-cores 2 --memory 64 --gpus 1
```

`--cores` is a scheduling ceiling in logical CPU threads. With
`--reserve-cores N`, the daemon automatically reads Linux's
`thread_siblings_list` topology at startup. It considers CPUs in its
inherited affinity mask in ascending order, choosing the first N distinct
physical cores and excluding all their hardware threads from job affinity.
No CPU IDs or SMT settings are needed. On an eight-core, sixteen-thread
host, reserving two full cores leaves twelve logical CPUs. The scheduler
uses the smaller of that remaining count and `--cores`.

Jobs share the remaining CPU mask. Subprocesses inherit it. The OS,
daemon and monitoring helpers keep their original affinity. Jobs can
explicitly change their own affinity, so this is intended for trusted
workloads. No cgroup delegation is needed. Missing topology or a reservation
that would leave no CPUs prevents startup. Omit the option or set it to zero
to leave affinity and scheduling capacity unchanged.

## Linux cgroup v2

For automatic setup, start rlurmd in its own delegated systemd service.
This example uses memory and task limits on a host that delegates both.

```sh
cargo build --release
systemd-run --user --unit=rlurmd --collect -p Delegate=yes -p KillMode=mixed \
  "$PWD/target/release/rlurmd" daemon --cores 16 --memory 64 --gpus 1 \
  --reserve-cores 2 --delegated --enforce-memory --pids-limit 512
```

Adjust the capacity for the host. The user service uses the systemd user
manager's environment. Pass `--setenv=CUDA_VISIBLE_DEVICES=0` before the
executable to specify a mask. Use `journalctl --user -u rlurmd` for logs
and `systemctl --user stop rlurmd` for a graceful stop.

`--delegated` requires a dedicated cgroup containing only the daemon under
`/sys/fs/cgroup`. It moves the daemon and future monitoring helpers into
a manager subgroup and enables the available CPU, memory, I/O and pids
controllers in the parent. Each job enters its own sibling group before
exec. Workers inherit membership even if they start a new session. This
mode requires successful cgroup setup even without the optional limits.

| Daemon flag | Per-job behavior |
| --- | --- |
| `--enforce-memory` | Set `memory.max` to the effective `mem_gb` in GiB and enable group OOM killing. Swap has no separate job limit. |
| `--enforce-cpu` | Set `cpu.max` to the requested CPU count over a 100 ms period. This limits aggregate CPU time without pinning workers to cores. |
| `--pids-limit N` | Set `pids.max` to N tasks including the main process, workers and threads. Allow space for numerical libraries' thread pools. |

Limits are independent. A missing requested controller prevents startup.
For example, if the user manager delegates only memory and pids, omit
`--enforce-cpu`. CPU time is still measured. With enforcement enabled,
a failed limit write or migration fails the job before Python runs.
These limits are intended for trusted jobs running as the daemon user.

Alternatively, set `RLURMD_CGROUP_ROOT` to an existing writable delegated
subtree instead of using `--delegated`. Enable the desired controllers in
its `cgroup.subtree_control` and allow the daemon to migrate children there.
With this variable alone and no enforcement flags, accounting remains
best effort. If setup fails, the job runs with blank cgroup counters.
With neither mechanism, the daemon uses process groups only.

## System metrics

Linux daemons sample the machine once per second, even with an empty queue.
`rlurmd top` shows current host usage alongside reservations. Run
`rlurmd status | jq .Status.host` for the latest sample. The read-only web
viewer shows up to five minutes of measurements under System and GPU tabs.

* CPU busy and I/O wait percentages use deltas from `/proc/stat` across
  all logical CPUs. The first sample has no rate. RAM used is total minus
  available. Swap usage, 1/5/15-minute load averages, runnable and total
  task counts, blocked tasks and cumulative context switches are also logged.
* For configured GPUs, two streaming `nvidia-smi` helpers cover the pool.
  The `gpus` array follows scheduler slot order. Readings include all work
  on the device, even outside rlurmd. GPU busy, memory busy, VRAM, power,
  temperature, SM and memory clocks come from the basic query.
* On supported systems, `dmon` adds SM utilization, SM occupancy, tensor
  activity and DRAM bandwidth utilization (GPM IDs 2, 3, 5 and 10).
  These are distinct percentages. A kernel can keep the GPU busy while
  using only a subset of SMs. Tensor activity measures time spent on
  tensor operations. Missing, warming up or stale counters are null.
  If the optional helper exits, basic monitoring continues.

The daemon keeps the latest 300 samples in memory. It also writes
`host.jsonl` under the data directory, rotating at 32 MiB and retaining
one `host.previous.jsonl`. File history spans restarts. Slot mappings can
change across restarts. Each line has a Unix timestamp in milliseconds.
The logger collects aggregate counters only, without process names or
command lines. Sampling and log failures are reported on daemon stderr.
Job scheduling and the per-job `--sample-ms` setting are independent.

## Job metrics

Each job writes `.rlurmd/metrics.csv` inside its job directory. Rows
include the job ID, Unix time and elapsed time in milliseconds, an event,
and optional cgroup counters. A separate per-job rlurmd process writes start
and terminal events outside the job cgroup. The runner owns cleanup even if
the sampler crashes. Missing samples or a missing final row can indicate a
monitoring failure. The scheduler record holds the exit code, signal or
launch error.

The daemon's `--sample-ms` sets the interval between resource samples
(100–60000 ms, default 250 for roughly 4 Hz). Use `--sample-ms 1000` for 1 Hz.
GPU polling stays at 1 Hz. Terminal events wake the sampler immediately.
Use actual elapsed times for rates since collection takes time.

| Measurement | Interpretation |
| --- | --- |
| CPU total, user, system and throttled time | Cumulative microseconds. Divide the change in `cpu_usec` by 1000 times the change in `elapsed_ms` for average logical CPUs used. |
| Memory | Current, peak, anonymous and file-backed bytes. Current usage can drop after workers exit. |
| Major page faults, OOM kills, task limit hits | Cumulative events. `tasks` is an instantaneous count including threads. |
| Device I/O | Cumulative bytes and operations summed across devices when the I/O controller is available. |
| CPU, memory and I/O stalls | Cumulative [pressure stall information](https://docs.kernel.org/accounting/psi.html) in microseconds (`some`, at least one task stalled). |

Unavailable counters are empty CSV fields. Use `--samples` to examine
changes over time, including gauges while workers are still alive.
The reporting script reads both CSV and legacy JSONL files, preferring CSV.
It emits JSON with nulls for missing values.

From the repository, query any data directory, including older sessions.

```sh
python3 scripts/metrics.py /data/rlurmd
python3 scripts/metrics.py /data/rlurmd --samples
```

The first command prints the latest complete measurement per job with
scheduler metadata. The second streams all measurements in job order.
Both read local files without a daemon or separate metrics database.
Malformed rows and invalid headers are reported on stderr. An incomplete
last line is ignored while the sampler is writing it.

GPU jobs run one `nvidia-smi` helper at 1 Hz for the assigned
devices. It writes timestamps, device IDs, utilization, memory use and power
to `.rlurmd/gpu.csv`. These are device-wide measurements. Diagnostics go to
`gpu.err`. Missing or failed GPU monitoring leaves the job running. CPU-only
jobs skip this helper. The aggregation script reads resource metrics only.

## Code layout

- `daemon/scheduler.rs` picks the highest-priority feasible candidate and assigns GPU indices. It only takes resource data and candidates in submission order.
- `daemon/job.rs` computes job transitions. `daemon/job_config.rs` parses and validates job configuration bytes.
- `daemon/queue.rs` owns the job list and applies transitions. `daemon/storage.rs` handles job directories, input files and status records.
- `daemon.rs` coordinates runners, requests, and waiting clients. `daemon/runner.rs` provides the process implementation of the runner interface.

Job inputs must be regular files. Leave `log.out` and `log.err` absent when
submitting. The runner creates them exclusively to avoid overwriting files.


## Tests

Run `cargo test` for unit tests, then `cargo build && python3 tests/daemon.py`
for end-to-end tests. These start private daemons in temporary directories,
simulate CUDA and nvidia-smi, and exercise cancellation, socket failures,
sampler crashes and record corruption. Run `python3 -B tests/cgroups.py` on a
Linux host with systemd user delegation for memory and pids to exercise
real limits, monitoring and detached worker cleanup in a temporary unit.
Test real GPU behavior separately.
