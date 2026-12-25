"use strict";
const $ = (id) => document.getElementById(id);
const escapeText = (text) =>
  String(text).replace(
    /[&<>"']/g,
    (c) =>
      ({
        "&": "&amp;",
        "<": "&lt;",
        ">": "&gt;",
        '"': "&quot;",
        "'": "&#39;",
      })[c],
  );
const svg = (paths) => '<svg class="icon" viewBox="0 0 24 24" aria-hidden="true">' + paths + "</svg>";
const icons = {
  pause: svg('<path d="M8 5v14M16 5v14"/>'),
  play: svg('<path d="M7 4v16l12-8Z"/>'),
};
const states = {
  running: "Running",
  queued: "Queued",
  done: "Done",
  failed: "Failed",
  cancelled: "Cancelled",
  interrupted: "Interrupted",
  abandoned: "Abandoned",
  staging: "Staging",
};
const filters = {
  all: "All jobs",
  running: "Running",
  queued: "Queue",
  finished: "Finished",
  failed: "Failed",
  staging: "Staging",
};
const ended = (j) => ["done", "cancelled", "failed", "interrupted", "abandoned"].includes(j.status);
const matches = (j, f) => f === "all" || (f === "finished" ? ended(j) : j.status === f);
function label(j) {
  if (j.quarantined) return "Quarantined";
  if (!j.manual) return states[j.status];
  return (
    { running: "Held", queued: "Hold queued", done: "Released" }[j.status] ?? "Hold · " + states[j.status]
  );
}
const badge = (j) => '<span class="badge ' + j.status + '">' + label(j) + "</span>";
const clock = (t) => new Date(t).toLocaleTimeString([], { hour12: false });
const dateTime = (t) =>
  t
    ? new Date(t).toLocaleString([], {
        month: "short",
        day: "numeric",
        hour: "2-digit",
        minute: "2-digit",
        second: "2-digit",
        hour12: false,
      })
    : "—";
function duration(ms) {
  if (ms == null) return "—";
  const s = Math.max(0, Math.floor(ms / 1000));
  return [Math.floor(s / 3600), Math.floor(s / 60) % 60, s % 60]
    .map((n) => String(n).padStart(2, "0"))
    .join(":");
}
let data,
  paused = false,
  online = false,
  filter = "all",
  selected = null,
  series = null;
const canInspect = (j) =>
  !j.manual && (j.started_ms != null || (j.previous_session && ended(j) && j.status !== "abandoned"));
const runtime = (j) =>
  j.started_ms && (j.finished_ms || !j.previous_session)
    ? (j.finished_ms || data.now_ms) - j.started_ms
    : null;
const waitTime = (j) =>
  j.submitted_ms && (j.started_ms || j.finished_ms || !j.previous_session)
    ? (j.started_ms || j.finished_ms || data.now_ms) - j.submitted_ms
    : null;
const statusRank = (j) =>
  j.status === "running" ? 0 : j.status === "queued" ? 1 : j.status === "staging" ? 3 : 2;
function compare(a, b) {
  switch ($("sort").value) {
    case "name":
      return a.name.localeCompare(b.name);
    case "duration":
      return (runtime(b) ?? -1) - (runtime(a) ?? -1);
    case "priority":
      return b.priority - a.priority;
    case "recent":
      return (b.submitted_ms || 0) - (a.submitted_ms || 0);
    default:
      return (
        statusRank(a) - statusRank(b) ||
        (a.status === "queued" ? b.priority - a.priority : 0) ||
        (b.finished_ms || 0) - (a.finished_ms || 0)
      );
  }
}

// Reconstruct scheduler reservations from session events, including jobs
// that ended before the viewer connected. Quarantine keeps the allocation.
const resources = [
  ["cpus", "CPU", "threads"],
  ["mem_gb", "RAM", "GiB"],
  ["gpus", "GPU", "devices"],
];
function reservationHistory(jobs, start, end) {
  const events = new Map([[start, [0, 0, 0]]]);
  function change(time, job, sign) {
    const t = Math.max(start, Math.min(end, time));
    const totals = events.get(t) ?? [0, 0, 0];
    resources.forEach(([key], i) => (totals[i] += sign * job[key]));
    events.set(t, totals);
  }
  for (const job of jobs) {
    if (job.previous_session || job.started_ms == null) continue;
    change(job.started_ms, job, 1);
    if (!job.quarantined && job.finished_ms != null) change(job.finished_ms, job, -1);
  }
  let totals = [0, 0, 0];
  const points = [];
  for (const [t, delta] of [...events].sort(([a], [b]) => a - b)) {
    totals = totals.map((v, i) => v + delta[i]);
    points.push([t, totals]);
  }
  return points;
}

let hover = null;
const plots = resources.map(([key, label, unit]) => {
  const el = document.createElement("div");
  el.innerHTML =
    '<div class="row"><b></b><span><strong>—</strong><span></span></span></div><canvas></canvas><small></small>';
  el.querySelector("b").textContent = label;
  $("capacity").append(el);
  const canvas = el.querySelector("canvas");
  canvas.onpointermove = (e) => {
    hover = Math.max(0, Math.min(1, (e.offsetX - 4) / (canvas.clientWidth - 8)));
    capacity();
  };
  canvas.onpointerleave = () => {
    hover = null;
    capacity();
  };
  return { key, unit, el, canvas };
});

function capacity() {
  if (!data || $("capacity").hidden) return;
  const end = data.now_ms;
  const seconds = Number($("history").value);
  const start = Math.min(end, Math.max(data.session_ms, seconds ? end - seconds * 1000 : 0));
  const points = reservationHistory(data.jobs, start, end);
  const time = start + (hover ?? 1) * (end - start);
  const values = hover == null ? null : points.findLast(([t]) => t <= time)?.[1];
  const stamp = end - start >= 86400000 ? dateTime : clock;
  $("cursor-time").textContent = hover == null ? stamp(start) + " – " + stamp(end) : stamp(time);
  plots.forEach(({ key, unit, el, canvas }, i) => {
    const max = data.capacity[key],
      held = data.reserved[key],
      lost = data.quarantined[key];
    const value = values?.[i] ?? held;
    el.querySelector("strong").textContent = value;
    el.querySelector("strong + span").textContent =
      " / " + max + " " + (max === 1 ? unit.replace(/s$/, "") : unit);
    el.querySelector("small").textContent = !max
      ? "None configured"
      : max - value + " free" + (lost && !values ? " · " + lost + " quarantined" : "");
    const w = canvas.clientWidth,
      h = canvas.clientHeight,
      scale = devicePixelRatio || 1;
    if (canvas.width !== Math.round(w * scale)) canvas.width = Math.round(w * scale);
    if (canvas.height !== Math.round(h * scale)) canvas.height = Math.round(h * scale);
    const g = canvas.getContext("2d");
    g.setTransform(scale, 0, 0, scale, 0, 0);
    g.clearRect(0, 0, w, h);
    const x = (t) => 4 + ((w - 8) * (t - start)) / (end - start || 1);
    const y = (n) => h - 5 - ((h - 10) * n) / (max || 1);
    g.fillStyle = "#e9eeeb";
    for (const level of [0, 0.5, 1]) g.fillRect(4, Math.round(y(max * level)), w - 8, 1);
    if (!max) return;
    g.beginPath();
    let previous = 0;
    for (const [t, counts] of points) {
      if (t > start) g.lineTo(x(t), y(previous));
      previous = counts[i];
      if (t === start) g.moveTo(x(t), y(previous));
      else g.lineTo(x(t), y(previous));
    }
    g.lineTo(x(end), y(held));
    g.strokeStyle = "#087c68";
    g.lineWidth = 1.6;
    g.stroke();
    g.lineTo(x(end), y(0));
    g.lineTo(x(start), y(0));
    g.fillStyle = "#087c6810";
    g.fill();
    if (values) {
      g.fillStyle = "#087c6880";
      g.fillRect(x(time), 0, 1, h);
    }
    g.beginPath();
    g.arc(x(time), y(value), 3, 0, Math.PI * 2);
    g.fillStyle = "#087c68";
    g.fill();
  });
}
$("history").onchange = capacity;
window.addEventListener("resize", capacity);
let page = 0;
const pageSize = 100;
function firstPage() {
  page = 0;
  table();
}
$("prev-page").onclick = () => {
  page--;
  table();
};
$("next-page").onclick = () => {
  page++;
  table();
};
function table() {
  if (!data) return;
  const all = data.jobs;

  for (const btn of $("filters").children) {
    const key = btn.dataset.filter;
    btn.setAttribute("aria-pressed", String(key === filter));
    btn.lastChild.textContent = all.filter((j) => matches(j, key)).length;
  }
  const query = $("search").value.trim().toLowerCase().replace(/^#/, "");
  const rows = all
    .filter(
      (j) => matches(j, filter) && (j.name.toLowerCase().includes(query) || String(j.id).includes(query)),
    )
    .sort(compare);
  $("time-heading").textContent = filter === "queued" ? "Waiting" : "Runtime";
  $("hint").hidden = filter !== "queued";
  $("hint").textContent =
    "Higher priorities run first when resources fit. Smaller jobs can pass a larger request.";
  const focused = document.activeElement.closest("#jobs a")?.id;
  page = Math.max(0, Math.min(page, Math.ceil(rows.length / pageSize) - 1));
  const offset = page * pageSize;
  $("pages").hidden = rows.length <= pageSize;
  $("prev-page").disabled = !page;
  $("next-page").disabled = offset + pageSize >= rows.length;
  $("jobs").innerHTML = rows
    .slice(offset, offset + pageSize)
    .map(
      (j) =>
        '<tr data-id="' +
        j.id +
        '"><td><a id="row-' +
        j.id +
        '" href="#job-' +
        j.id +
        '">' +
        escapeText(j.name) +
        "</a></td><td>" +
        j.id +
        "</td><td>" +
        badge(j) +
        "</td><td>" +
        (j.cpus ?? "—") +
        "</td><td>" +
        (j.mem_gb ? j.mem_gb + " GiB" : "—") +
        "</td><td>" +
        (j.cpus != null ? j.gpus : "—") +
        "</td><td>" +
        (j.cpus != null ? j.priority : "—") +
        "</td><td>" +
        duration(filter === "queued" ? waitTime(j) : runtime(j)) +
        "</td></tr>",
    )
    .join("");
  if (focused) $(focused)?.focus({ preventScroll: true });
  $("empty").hidden = rows.length !== 0;
  $("empty").textContent = all.length ? "No jobs match this view." : "No jobs recorded.";
  $("shown").textContent =
    rows.length > pageSize
      ? offset + 1 + "–" + Math.min(rows.length, offset + pageSize) + " of " + rows.length
      : "Showing " + rows.length + " of " + all.length + " jobs";
}
function outcome(j) {
  const o = j.outcome;
  if (o === "capacity_lost") return "Capacity lost";
  if (o?.exit != null) return "Exit " + o.exit;
  if (o?.signal != null) return "Signal " + o.signal;
  if (o?.launch_error != null) return "Launch error";
  if (o?.runner_error != null) return "Runner error";
  return label(j);
}
function details() {
  if (!selected) return;
  const j = data?.jobs.find((j) => j.id === selected);
  if (!j) {
    series = null;
    $("metadata").innerHTML = '<h2 id="job-title">Job unavailable</h2>';
    $("charts").replaceChildren();
    $("detail-note").textContent = online
      ? "This ID is outside retained history."
      : "Waiting for the scheduler.";
    return;
  }
  const entries = [
    ["CPU threads", j.cpus ?? "—"],
    ["Memory", j.mem_gb ? j.mem_gb + " GiB" : "—"],
    ["GPUs", j.gpus],
    ["Submitted", dateTime(j.submitted_ms)],
    ["Started", dateTime(j.started_ms)],
    ["Finished", dateTime(j.finished_ms)],
    ["Queue time", duration(waitTime(j))],
    ["Runtime", duration(runtime(j))],
    ["Priority", j.priority],
    ["Outcome", outcome(j)],
    ["Session", j.previous_session ? "Previous" : "Current"],
  ];
  if (j.gpu_slots.length) entries.push(["GPU slots", j.gpu_slots.join(", ")]);
  $("metadata").innerHTML =
    '<div class="row"><h2 id="job-title">' +
    escapeText(j.name) +
    "</h2>" +
    badge(j) +
    "</div>" +
    '<div class="mono">#' +
    j.id +
    "</div><dl>" +
    entries.map(([label, value]) => "<div><dt>" + label + "</dt><dd>" + value + "</dd></div>").join("") +
    "</dl>";
  $("range").disabled = !canInspect(j);
  if (j.manual && j.status !== "queued") {
    $("charts").replaceChildren();
    $("detail-note").textContent = "Manual reservation. No process or metrics.";
    return;
  }
  if (!canInspect(j)) {
    $("charts").replaceChildren();
    const deficits = [];
    if (j.status === "queued") {
      for (const [key, unit] of [
        ["cpus", "CPU threads"],
        ["mem_gb", "GiB RAM"],
        ["gpus", "GPU slots"],
      ]) {
        const extra = j[key] - (data.capacity[key] - data.reserved[key]);
        if (extra > 0) deficits.push(extra + " more " + unit);
      }
    }
    $("detail-note").textContent = deficits.length
      ? "Waiting for " + deficits.join(" and ") + "."
      : "No samples. This job did not start.";
  }
}

let hostSamples = [],
  hostSession,
  hostPending = false,
  lastFetch = 0;
let view = "reservations";

function switchView(next) {
  view = next;
  for (const button of $("views").children)
    button.setAttribute("aria-pressed", String(button.dataset.view === view));
  const reservations = view === "reservations";
  $("capacity").hidden = $("history").hidden = !reservations;
  $("host").hidden = reservations;
  if (reservations) capacity();
  else refreshHost();
}
$("views").onclick = (e) => {
  if (e.target.dataset.view) switchView(e.target.dataset.view);
};

function rememberHost(samples) {
  const byTime = new Map([...hostSamples, ...samples].map((s) => [s.unix_ms, s]));
  hostSamples = [...byTime.values()]
    .filter(
      (s) => s.unix_ms >= data.session_ms && s.unix_ms <= data.now_ms && data.now_ms - s.unix_ms <= 300000,
    )
    .sort((a, b) => a.unix_ms - b.unix_ms)
    .slice(-300);
}

async function refreshHost() {
  if (!data) return;
  if (hostSession !== data.session_ms) {
    hostSession = data.session_ms;
    hostSamples = [];
    lastFetch = 0;
    $("views")
      .querySelectorAll("[data-slot]")
      .forEach((b) => b.remove());
    for (let i = 0; i < data.capacity.gpus; i++) {
      const button = document.createElement("button");
      button.dataset.view = button.dataset.slot = String(i);
      button.textContent = "GPU " + i;
      button.setAttribute("aria-pressed", String(view === String(i)));
      $("views").append(button);
    }
    if (Number(view) >= data.capacity.gpus) switchView("system");
  }
  if (view === "reservations") return;
  rememberHost(data.host ? [data.host] : []);
  drawHost();
  if (!data.host || paused || !online || hostPending || data.now_ms - lastFetch < 30000) return;
  const session = hostSession;
  hostPending = true;
  lastFetch = data.now_ms;
  try {
    const response = await fetch("api/host", { signal: AbortSignal.timeout(3500) });
    if (!response.ok) throw Error();
    const history = await response.json();
    if (session === hostSession && !paused) {
      rememberHost(history);
      drawHost();
    }
  } catch {
    if (view !== "reservations")
      $("host-note").textContent = "History unavailable. Showing recent live samples.";
  } finally {
    hostPending = false;
  }
}

function drawHost() {
  if (!data || view === "reservations") return;
  $("cursor-time").textContent = "Last 5 min";
  const container = $("host-charts");
  container.replaceChildren();
  const note = $("host-note"),
    h = data.host;
  if (!h || data.now_ms - h.unix_ms > 3500) {
    note.textContent = h ? "System metrics stale." : "Waiting for system metrics.";
    return;
  }
  const plot = (label, read, unit, scale = 1, ceiling) => {
    const points = hostSamples.map((s) => {
      const n = read(s);
      return [s.unix_ms, n == null ? null : n / scale];
    });
    chart(label, points, unit, "#087c68", clock, container, ceiling);
  };
  if (view === "system") {
    note.textContent =
      "Host totals · " +
      h.running +
      " runnable of " +
      h.tasks +
      " tasks · " +
      h.blocked +
      " blocked · Load " +
      h.load.map((n) => n.toFixed(2)).join(" / ");
    plot("CPU busy", (s) => s.cpu_percent, "%", 1, 100);
    plot("RAM used", (s) => s.memory_bytes, "GiB", 2 ** 30, h.memory_total_bytes / 2 ** 30);
    plot("Load · 1 min", (s) => s.load[0], "");
    plot("I/O wait", (s) => s.iowait_percent, "%", 1, 100);
    plot("Swap used", (s) => s.swap_bytes, "GiB", 2 ** 30, h.swap_total_bytes / 2 ** 30);
    plot("Runnable tasks", (s) => s.running, "");
  } else {
    const gpu = h.gpus[view];
    note.textContent = !gpu
      ? "GPU readings unavailable."
      : "Device-wide · Scheduler slot " +
        view +
        (gpu.total_mib ? " · " + gpu.total_mib + " MiB VRAM" : "") +
        (gpu.sm_util == null ? " · Performance counters unavailable or warming up." : "");
    for (const [label, key, unit] of [
      ["GPU busy", "utilization", "%"],
      ["VRAM used", "memory_mib", "MiB"],
      ["Power", "watts", "W"],
      ["SM utilization", "sm_util", "%"],
      ["SM occupancy", "sm_occupancy", "%"],
      ["Tensor activity", "tensor_active", "%"],
      ["SM clock", "sm_mhz", "MHz"],
      ["Memory clock", "memory_mhz", "MHz"],
      ["Temperature", "temperature_c", "°C"],
      ["Memory busy", "memory_busy", "%"],
      ["DRAM bandwidth", "dram_bw_util", "%"],
    ])
      plot(
        label,
        (s) => s.gpus[view]?.[key],
        unit,
        1,
        unit === "%" ? 100 : key === "memory_mib" ? gpu?.total_mib : undefined,
      );
  }
}
window.addEventListener("resize", drawHost);

function chart(label, points, unit, color, formatTime, container = $("charts"), ceiling) {
  const segments = [];
  let segment;
  for (const point of points) {
    if (!Number.isFinite(point[1])) {
      segment = null;
      continue;
    }
    if (!segment || (container === $("host-charts") && point[0] - segment.at(-1)[0] > 2500)) {
      segment = [];
      segments.push(segment);
    }
    segment.push(point);
  }
  if (!segments.length) return;
  const values = segments.flat();
  const el = document.createElement("div");
  el.className = "chart";
  el.innerHTML =
    '<div class="row"><span></span><strong></strong></div><canvas></canvas><div class="row"><small></small><small></small></div>';
  container.append(el);
  el.querySelector("span").textContent = label;
  const canvas = el.querySelector("canvas"),
    g = canvas.getContext("2d");
  const w = canvas.clientWidth,
    h = canvas.clientHeight,
    ratio = window.devicePixelRatio || 1;
  canvas.width = w * ratio;
  canvas.height = h * ratio;
  g.scale(ratio, ratio);
  const start = points[0][0],
    end = points.at(-1)[0],
    max = Math.max(0.01, ceiling ?? 0, ...values.map((p) => p[1]));
  const x = (t) => 2 + ((w - 4) * (t - start)) / (end - start || 1),
    y = (n) => h - 4 - ((h - 10) * n) / max;
  const [left, right] = el.querySelectorAll("small");
  left.textContent = formatTime(start);
  right.textContent = formatTime(end);
  function draw(i) {
    const [timestamp, value] = values[i];
    el.querySelector("strong").textContent = Number(value.toFixed(2)) + " " + unit;
    right.textContent = formatTime(timestamp);
    g.clearRect(0, 0, w, h);
    g.strokeStyle = "#ebeff4";
    g.lineWidth = 1;
    for (const t of [0.1, 0.5, 0.9]) {
      g.beginPath();
      g.moveTo(0, h * t);
      g.lineTo(w, h * t);
      g.stroke();
    }
    const gradient = g.createLinearGradient(0, 0, 0, h);
    gradient.addColorStop(0, color + "38");
    gradient.addColorStop(1, color + "04");
    g.lineWidth = 1.6;
    g.strokeStyle = color;
    for (const line of segments) {
      g.beginPath();
      for (const [t, n] of line) g.lineTo(x(t), y(n));
      g.stroke();
      g.lineTo(x(line.at(-1)[0]), h);
      g.lineTo(x(line[0][0]), h);
      g.fillStyle = gradient;
      g.fill();
    }
    g.beginPath();
    g.arc(x(timestamp), y(value), 3, 0, 2 * Math.PI);
    g.fillStyle = color;
    g.fill();
  }
  const latest = () => {
    draw(values.length - 1);
    if (points.at(-1)[1] == null) el.querySelector("strong").textContent = "—";
  };
  latest();
  canvas.onpointermove = (e) => {
    let i = 0;
    while (i + 1 < values.length && (x(values[i][0]) + x(values[i + 1][0])) / 2 < e.offsetX) i++;
    draw(i);
  };
  canvas.onpointerleave = latest;
}
function renderSeries() {
  if (!series) return;
  $("charts").replaceChildren();
  const { samples, gpu, truncated, skipped } = series;
  const sec = Number($("range").value);
  const last = samples.at(-1);
  const points = samples.filter((p) => !sec || p.elapsed_ms >= last.elapsed_ms - sec * 1000);
  const notes = [];
  if (!points.length) notes.push("No resource samples available.");
  else {
    notes.push(points.length + " points · last update " + clock(last.unix_ms) + ".");
    if (!points.some((p) => p.cpu_usec != null || p.memory_bytes != null))
      notes.push("No cgroup CPU or memory counters.");
    if (last.peak_memory_bytes != null)
      notes.push("Peak RAM " + (last.peak_memory_bytes / 2 ** 30).toFixed(2) + " GiB.");
    if (last.oom_kills) notes.push(last.oom_kills + " OOM kills.");
    if (["start", "sample"].includes(last.event) && data?.jobs.some((j) => j.id === selected && ended(j)))
      notes.push("Missing terminal sample.");
  }
  const line = (key, label, unit, color, scale = 1, rate = false) => {
    const vals = points.map((p, i) => {
      const prev = points[i - 1];
      let n = p[key];
      if (rate)
        n =
          n != null && prev?.[key] != null && p.elapsed_ms > prev.elapsed_ms && n >= prev[key]
            ? ((n - prev[key]) * 1000) / (p.elapsed_ms - prev.elapsed_ms)
            : null;
      return [p.unix_ms, n == null ? null : n / scale];
    });
    chart(label, vals, unit, color, clock);
  };
  line("cpu_usec", "CPU", "cores", "#137f75", 1e6, true);
  line("memory_bytes", "RAM", "GiB", "#5869d3", 2 ** 30);
  line("tasks", "Tasks", "", "#137f75");
  line("cpu_stall_usec", "CPU stall", "%", "#aa6619", 1e4, true);
  line("read_bytes", "Read", "MiB/s", "#5869d3", 2 ** 20, true);
  line("write_bytes", "Write", "MiB/s", "#137f75", 2 ** 20, true);
  line("memory_stall_usec", "RAM stall", "%", "#aa6619", 1e4, true);
  line("io_stall_usec", "I/O stall", "%", "#aa6619", 1e4, true);
  if (gpu.length) notes.push("GPU readings are device-wide.");
  else if (data?.jobs.some((j) => j.id === selected && j.gpus)) notes.push("No GPU samples available.");
  for (const index of new Set(gpu.map((s) => s.index))) {
    // nvidia-smi emits host-local wall time. Use a common artificial zone
    // for time differences, leaving the displayed host time unchanged.
    const group = gpu
      .filter((s) => s.index === index)
      .map((s) => ({ ...s, time: Date.parse(s.timestamp.replaceAll("/", "-").replace(" ", "T") + "Z") }))
      .filter((s) => Number.isFinite(s.time));
    const rows = group.filter((s) => !sec || group.at(-1).time - s.time <= sec * 1000);
    for (const [key, label, unit] of [
      ["utilization", "load", "%"],
      ["memory_mib", "memory", "MiB"],
      ["watts", "power", "W"],
    ]) {
      chart(
        "GPU " + index + " " + label,
        rows.map((s) => [s.time, s[key]]),
        unit,
        "#ac6219",
        (t) => new Date(t).toISOString().slice(11, 19),
      );
    }
  }
  if (!online) notes.unshift("Offline · measurements may be stale.");
  if (series.sampled) notes.push("Long series are downsampled.");
  if (truncated) notes.push("Showing only the latest part of the history.");
  if (skipped) notes.push("Skipped " + skipped + " invalid rows.");
  $("detail-note").textContent = notes.join(" ");
}

let generation = 0,
  fetching = null,
  inspectedPrevious = false;
async function refreshMetrics() {
  const id = selected;
  const job = data?.jobs.find((j) => j.id === id);
  if (!online || !job || !canInspect(job) || (job.previous_session && inspectedPrevious)) return;
  if (fetching === id) return;
  fetching = id;
  inspectedPrevious = !!job.previous_session;
  const version = ++generation;
  try {
    const response = await fetch("api/jobs/" + id + "/metrics", { signal: AbortSignal.timeout(4000) });
    if (!response.ok) throw Error();
    const body = await response.json();
    if (version !== generation) return;
    series = body;
    renderSeries();
  } catch {
    if (version !== generation) return;
    series = null;
    $("detail-note").textContent = "Metrics unavailable. The sampler may be starting or missing.";
    $("charts").replaceChildren();
  } finally {
    if (fetching === id) fetching = null;
  }
}
function openJob() {
  inspectedPrevious = false;
  const hash = location.hash.match(/^#job-(\d+)$/);
  selected = hash ? Number(hash[1]) : null;
  generation++;
  series = null;
  $("charts").replaceChildren();
  if (!selected) {
    $("drawer").close();
    return;
  }
  $("drawer").showModal();
  $("drawer").scrollTop = 0;
  $("detail-note").textContent = "Loading samples…";
  details();
  refreshMetrics();
}
function updateStatus() {
  $("connection").textContent = paused ? "Paused" : online ? "Live" : "Offline";
  $("connection").className = paused ? "" : online ? "live" : "offline";
  $("pause").innerHTML = paused ? icons.play : icons.pause;
  $("pause").title = paused ? "Resume updates" : "Pause updates";
  $("pause").setAttribute("aria-label", $("pause").title);
  const issue = !online
    ? "Scheduler unavailable. " +
      (data ? "Showing the last snapshot. " : "") +
      "Check that the daemon is running and up to date."
    : data.quarantined.cpus
      ? "Cleanup failed. Some resources are quarantined until the daemon restarts."
      : "";
  $("notice").hidden = !issue;
  $("notice").textContent = issue;
}
let polling = false;
async function poll() {
  if (paused || polling) return;
  polling = true;
  try {
    const revision = data?.history_revision;
    const res = await fetch("api/status", {
      signal: AbortSignal.timeout(10000),
      headers: revision ? { "X-Rlurmd-History": String(revision) } : {},
    });
    if (!res.ok) throw Error();
    const fresh = await res.json();
    if (paused) return;
    if (revision && fresh.history_revision === revision && fresh.jobs.length === fresh.active_count) {
      fresh.jobs = fresh.jobs.concat(data.jobs.slice(data.active_count));
    }
    if (data && data.session_ms !== fresh.session_ms) {
      inspectedPrevious = false;
      generation++;
      series = null;
      $("charts").replaceChildren();
    }
    data = fresh;
    online = true;
    $("updated").textContent = clock(data.now_ms);
    $("uptime").textContent = "Uptime " + duration(data.now_ms - data.session_ms);
    capacity();
    refreshHost();
    table();
    details();
    if (
      selected &&
      (!series ||
        !data.jobs.some((j) => j.id === selected && ended(j)) ||
        !["done", "failed", "cancelled", "launch_error"].includes(series.samples.at(-1)?.event))
    )
      refreshMetrics();
  } catch {
    online = false;
    generation++;
    if (!data) $("empty").textContent = "Waiting for the scheduler…";
    if (selected) $("detail-note").textContent = "Offline · measurements may be stale.";
  } finally {
    polling = false;
    updateStatus();
  }
}
for (const [key, label] of Object.entries(filters)) {
  const button = document.createElement("button");
  button.dataset.filter = key;
  button.append(label, document.createElement("span"));
  button.onclick = () => {
    filter = key;
    firstPage();
  };
  $("filters").append(button);
}
$("search").oninput = firstPage;
$("sort").onchange = firstPage;
$("pause").onclick = () => {
  paused = !paused;
  updateStatus();
  if (!paused) poll();
};
$("jobs").onclick = (e) => {
  const row = e.target.closest("tr");
  if (row) {
    e.preventDefault();
    location.hash = "job-" + row.dataset.id;
  }
};
$("close").onclick = () => $("drawer").close();
$("drawer").onclose = () => {
  history.replaceState(null, "", location.pathname + location.search);
  $("row-" + selected)?.focus({ preventScroll: true });
  selected = null;
  series = null;
  generation++;
};
$("drawer").onclick = (e) => {
  if (e.target === $("drawer") && e.clientX < $("drawer").getBoundingClientRect().left) $("drawer").close();
};
$("range").onchange = renderSeries;
window.addEventListener("hashchange", openJob);
window.addEventListener("resize", renderSeries);
window.addEventListener("keydown", (e) => {
  if (e.key === "/" && !selected && document.activeElement !== $("search")) {
    e.preventDefault();
    $("search").focus();
  }
});
capacity();
$("pause").innerHTML = icons.pause;
if (location.hash) openJob();
poll();
setInterval(poll, 1000);
