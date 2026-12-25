# Read-only job monitor

The frontend uses plain HTML, CSS and JavaScript. The Rust web viewer
embeds these files at build time. From the repository root, run
`cargo run -- web` after editing them. No Node build or CDN is required.

The page polls once per second. The overview graphs show CPU, RAM and GPU
reservations over the current daemon session. Choose a shorter time range
or point anywhere on a graph to inspect all three at once. Each graph runs
from zero to configured capacity. Job start and finish times determine the
steps. Holds count while granted and quarantined resources stay reserved.
Select **System** for measured Linux host totals or a **GPU** slot for
device-wide counters over the last five minutes. Both include external
workloads. Point at a graph to inspect individual readings. Open a job
for measurements attributed to the job and its assigned devices.

The job list also includes earlier sessions retained in the daemon’s
metadata cache. Search and filters cover the full list, displayed 100 rows
at a time. Older jobs never count toward this session's reservations.
Opening a previous job requests its metrics once, including for legacy
records with no recorded start time. Missing files leave the job visible.

Press `/` to search. Click a job to open
its details or use a `#job-123` fragment for a direct link. Queue order
defaults to priority then submission order. A queued job can be bypassed
if it doesn't fit. Select a graph range or point at a chart to inspect
values. Pause updates to inspect a snapshot. Manual reservations appear in
the queue and show as Held once granted. They have no metrics. The viewer
shows scheduler slots and omits the CUDA UUIDs.

## Local API

The viewer binds to `127.0.0.1:8766` by default. Only the following
read endpoints and the three embedded frontend files are served.

- `GET /api/status` returns active jobs, retained history, reservations,
  capacity, the latest host sample and timestamps. Local paths and detailed error messages are
  withheld. The first `active_count` entries are live. A client holding the
  remaining entries can send its `history_revision` in `X-Rlurmd-History`.
  When that revision matches, the response contains only the live prefix.
  A changed revision replaces the whole list.
- `GET /api/host` returns up to 300 system samples from the current daemon
  session. The viewer requests `Monitor` and `HostHistory` from the daemon.
- `GET /api/jobs/{id}/metrics` accepts a numeric ID for a started job or a
  retained previous job that may have samples. It reads complete rows from the last 512 KiB of each metrics
  CSV and reports skipped rows and truncation. Long histories are reduced
  to at most 480 points per series. Ranges end at the last sample in each
  series. Downsampling can hide short spikes. Use the on-disk files for
  full resolution or previous sessions.

A disconnected daemon returns HTTP 503 and the page retries automatically.
A missing job or unavailable metrics file returns 404. The server never
exposes raw log files, job scripts, arbitrary file paths or a socket proxy.
The HTTP viewer has no login. Anyone allowed through a proxy can see job
names, outcomes and metrics.

## Optional reverse proxy

The local viewer can be embedded in a dashboard. For example, if a proxy
for `paul:8766` forwards to `127.0.0.1:18766` and preserves the Host header,
the viewer command would be

```sh
./target/release/rlurmd web --port 18766 --allow-host paul
```

Use additional `--allow-host` flags for other exact hostnames. This only
changes accepted HTTP Host headers. It does not configure network access
or publish a service. Keep access restricted to trusted users. A proxy
using a path prefix must strip the prefix and serve the page at a URL
ending in a slash. The page uses relative asset and API URLs.
