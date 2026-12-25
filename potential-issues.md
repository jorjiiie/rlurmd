# Potential issues

## Confirmed failure modes

- **Stale records.** If a record write fails, a successful cancellation can
  leave a job marked queued on disk. After restart, an explicit resubmission
  can run that job again.
- **Conflicting daemons.** The lock lives under `$HOME`. Two daemons with
  different home directories can share a data directory and overwrite each
  other's job records.
- **Ignored resource overrides.** Raw socket submissions can contain
  misspelled fields that the daemon silently ignores. The job runs with
  the settings from `job.toml`.
- **Misleading reports.** Extra fields in legacy metrics JSONL can overwrite
  the recorded job ID, status or outcome in the report. The underlying
  scheduler record is unaffected.
- **Blocked logging.** A full stderr pipe can stall the daemon's only
  scheduler thread, including cancellation and cleanup.
- **Silent monitoring failures.** A GPU helper can exit without a daemon
  warning. A resource sampler crash may only surface when the job ends.
  Either can leave incomplete metrics for a successful job.
- **Clean shutdown status after cleanup failure.** The daemon can exit zero
  even when a job reports a runner error during shutdown.

## Job and output integrity

- `main.py` exiting ends the job. The runner kills remaining workers even
  after exit zero. A background writer can leave a partial checkpoint and
  the job can still report success. See the [job contract](JOB-SPEC.md).
- Submitted scripts remain mutable. A script truncated while queued can
  run as an empty program and exit zero. Imports and datasets can also
  change between submission and launch.
- Jobs that share an output path can overwrite each other's work. The
  scheduler only manages its own logs and metrics.
- A disconnected client may have sent a request that already took effect.
  Retrying a cancellation by name can target a different job.

## Cleanup and resource limits

- Without a cgroup, detached workers can outlive a job and keep using
  devices or writing files after the scheduler releases its reservation.
- If reading `cgroup.events` fails, cleanup can return before trying
  `cgroup.kill`. Detached workers may survive even with delegation.
- An unreaped zombie can keep a process group visible until the cleanup
  timeout. The daemon then quarantines the reservation until restart.
- A crash can leave workers and monitors behind. Restart clears in-memory
  reservations and assumes the configured resources are available.
- A steady stream of small jobs can indefinitely delay a larger job,
  even one with higher priority.
- CPU and memory reservations have no hard limits unless enforcement is
  enabled. Available controllers depend on host delegation. Task limits
  count threads, including numerical library thread pools.
- GPU masks cannot exclude other users from a device. Jobs can also
  change their own affinity and environment.
- Client connections and helpers share the daemon's file descriptor
  budget. Slow storage and synchronous process launches can delay requests.

## Observability gaps

- Ordinary launch failures and nonzero exits can leave daemon stderr
  empty. The outcome is available through `rlurmd wait ID`.
- A missing counter means unavailable data. Short bursts can fall between
  samples, and GPU measurements include unrelated activity on the device.
- The reporting script can omit jobs with missing metrics, invalid headers
  or no complete rows. The last available sample may predate completion.
