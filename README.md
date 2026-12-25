# rlurmd 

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

## Running an experiment

1. Run `rlurmd stage` to get a numeric ID and an absolute job directory.
2. Write [job.toml](examples/job.toml) and `main.py` there. Optionally set
   `python` under `[job]` to an absolute interpreter path. The default is `python3`.
3. Run `rlurmd submit ID`. The daemon runs Python from the job directory.
   Relative outputs land there alongside `log.out` and `log.err`.
4. Use `rlurmd ls` for session status, `rlurmd priority ID VALUE` to edit
   queued priority (for example, `rlurmd priority 42 -10`), and `rlurmd cancel ID` to cancel queued or running jobs.

The scheduler starts as many jobs as fit the configured CPU, RAM and GPU
capacity. Among jobs that fit, higher priority wins and submission order
breaks ties. A smaller job can pass one waiting for more capacity, so a
steady stream of small jobs can delay a large one. Running jobs keep their
reservations through cancellation until their runner finishes cleanup.

For example, with 8 cores, 32 GB and 2 GPUs, two jobs requesting 4 cores,
16 GB and 1 GPU each can run together. Each gets a distinct device via
`CUDA_VISIBLE_DEVICES`. CPU and RAM requests are reservations only. Jobs
can exceed them. The daemon rejects requests above usable capacity.

For whole NVIDIA GPUs, the daemon uses the first `--gpus` entries in its
inherited `CUDA_VISIBLE_DEVICES` mask. Use distinct numeric ordinals or
full `GPU-...` UUIDs. With no mask the daemon starts at CUDA ordinal zero.
For numeric assignments a short-lived Python helper asks the CUDA driver
for UUIDs at startup. If lookup fails, jobs keep their original ordinals
and GPU sampling is disabled because CUDA and nvidia-smi can disagree
about device numbering. In that case the configured count is unverified.
CPU-only jobs get an empty mask. Jobs run as the daemon user and can
override their own environment. Only run trusted code.

## Waiting for a job

Run `rlurmd wait ID` after submission to block until the job finishes or
is cancelled. It prints the final job record under the JSON key `Wait`.
The command exits zero on success and nonzero on failure or cancellation.
The job's own exit code or signal is in `Wait.outcome`.

Already finished jobs return immediately. Unknown and unsubmitted IDs
return an error. Waits belong to the current daemon session. Disconnecting
a waiter leaves the job running. Up to 48 waits can be active at once.

## Lifecycle

Jobs move from staging to queued to running. A launch error finishes the job
with a diagnostic. A running job finishes with an exit code or signal.
Exit zero means success. Queued and running jobs can also become cancelled.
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
workers before restarting. The next session starts empty and assumes
all configured devices are available. Each
`records/ID.json` holds the last successfully recorded status. Writes are best effort.
A storage error can leave this record missing or stale. The live queue and
wait notifications still reflect the in-memory state. For a previously staged
or queued job, run `rlurmd submit ID` again. This reads the current files
and discards previous CLI overrides and priority edits.

## Job metrics

Each job writes `.rlurmd/metrics.csv` inside its working directory. Rows
include the job ID, Unix time and elapsed time in milliseconds, an event,
and optional cgroup counters. A separate per-job rlurmd process writes start and terminal
events and samples roughly once a second outside the job cgroup. The runner
owns cleanup even if the sampler crashes. Missing samples or a missing final
row can indicate a monitoring failure. The scheduler record holds the exit code, signal or launch error.

For Linux cgroup v2 accounting, set `RLURMD_CGROUP_ROOT` on the daemon to
an existing writable delegated subtree. The daemon user needs permission
to create children and migrate jobs from the daemon's cgroup. Enable the
memory and I/O controllers in the parent for those counters. rlurmd does
not configure delegation or enforce quotas. Each child joins its job
cgroup before exec, so ordinary descendants are accounted for together.
If setup or migration fails, the daemon logs a warning and runs the job
with blank cgroup counters. Timing and GPU monitoring remain independent.

CPU time (microseconds), OOM kills and device I/O bytes are cumulative.
Memory usage and peak are bytes. Unavailable counters are empty CSV fields.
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

GPU jobs with resolved device UUIDs run one `nvidia-smi` helper at 1 Hz for the assigned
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
sampler crashes and record corruption. Real GPU and delegated cgroup
behavior still need validation on a Linux host.
