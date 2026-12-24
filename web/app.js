"use strict";

// The page refreshes /api/state every 5 s and history every 30 s. Elements are created
// once and then updated, so a refresh never disturbs a label being typed.
// Text from the server is only ever set with textContent.

const STATE_MS = 5000;
const HISTORY_MS = 30000;
const RANGES = { "1h": 3600e3, "24h": 86400e3, "7d": 7 * 86400e3 };

const $ = (id) => document.getElementById(id);
const tiles = new Map(); // node id -> tile
let state = null;
let detailId = null; // node shown in the drill-down, or null on the overview
let detailName = null;
let shownHistory = null;
let historyRequest = 0;
let logStamp = null;

// ---------- helpers

function el(tag, attrs = {}, ...children) {
  const node = document.createElement(tag);
  for (const [key, value] of Object.entries(attrs)) {
    if (key === "class") node.className = value;
    else node.setAttribute(key, value);
  }
  node.append(...children);
  return node;
}

function svg(tag, attrs = {}, text) {
  const node = document.createElementNS("http://www.w3.org/2000/svg", tag);
  for (const [key, value] of Object.entries(attrs)) node.setAttribute(key, value);
  if (text !== undefined) node.textContent = text;
  return node;
}

async function api(path, method = "GET", body) {
  const options = { method };
  if (method !== "GET") {
    options.headers = { "Content-Type": "application/json" };
    options.body = JSON.stringify(body ?? {});
  }
  const response = await fetch(path, options);
  const data = await response.json().catch(() => null);
  if (!response.ok) throw new Error(data?.error ?? `The dashboard answered with error ${response.status}`);
  return data;
}

function duration(ms) {
  const s = Math.max(0, Math.floor(ms / 1000));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m`;
  const h = Math.floor(m / 60);
  if (h < 24) return `${h}h ${m % 60}m`;
  return `${Math.floor(h / 24)}d ${h % 24}h`;
}

const ago = (ts) => `${duration(state.now - ts)} ago`;
const clock = (ts) => new Date(ts).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
const dateTime = (ts) =>
  new Date(ts).toLocaleString([], { weekday: "short", day: "numeric", month: "short", hour: "2-digit", minute: "2-digit", second: "2-digit" });
const withUnit = (metric, value) => `${value.toFixed(metric.decimals)} ${metric.unit}`;
const nodeName = (node) => node.label || `Node ${node.id}`;

function notice(text) {
  $("notice").textContent = text;
  clearTimeout(notice.timer);
  notice.timer = setTimeout(() => { $("notice").textContent = ""; }, 8000);
}

function table(headings, rows) {
  const head = el("tr", {}, ...headings.map((text) => el("th", { scope: "col" }, text)));
  const body = rows.map((cells) =>
    el("tr", {}, ...cells.map((cell) => (cell instanceof Node ? cell : el("td", {}, cell)))));
  return el("table", {}, el("thead", {}, head), el("tbody", {}, ...body));
}

/** Runs `action` with `button` disabled, and shows any error. */
async function whileBusy(button, busyText, action) {
  const text = button.textContent;
  button.disabled = true;
  button.textContent = busyText;
  try {
    await action();
  } catch (err) {
    notice(err.message);
  } finally {
    button.disabled = false;
    button.textContent = text;
  }
}

// ---------- status

function statusOf(node) {
  // A node that was never found has nothing to be unknown about: it isn't answering.
  if (!node.found && state.gateway.connected) return { kind: "offline", text: "Not found yet" };
  const text = { online: "Online", offline: "Offline", unknown: "Unknown" }[node.status];
  return { kind: node.status, text };
}

function showStatus(target, node) {
  const { kind, text } = statusOf(node);
  target.className = `status ${kind}`;
  target.textContent = text;
}

function sinceText(node) {
  if (node.not_configured) return "The gateway doesn't know this node. Add its id to RX_NODES in the firmware.";
  if (!node.found && !state.gateway.connected) return "Not found yet";
  if (!node.found) return "Switch the node on, then press Scan now.";
  const time = duration(state.now - node.since);
  if (node.status === "online") return `Online for ${time}`;
  if (node.status === "offline") return `Offline for ${time}`;
  return `Not checked for ${time}`;
}

// ---------- name with label editor

function nameEditor(node, linked) {
  const box = el("div", { class: "name" });
  const text = linked ? el("a", { href: `#/node/${node.id}` }) : el("span");
  const heading = el("h2", {}, text);
  const edit = el("button", { type: "button", class: "edit" });
  const input = el("input", { type: "text", maxlength: "40", placeholder: "Living room", "aria-label": `Label for node ${node.id}` });
  const form = el("form", {}, input, el("button", { type: "submit" }, "Save"));
  form.hidden = true;
  box.append(heading, edit, form);
  let current = node;

  const close = () => {
    form.hidden = true;
    heading.hidden = edit.hidden = false;
    edit.focus();
  };
  edit.addEventListener("click", () => {
    input.value = current.label;
    form.hidden = false;
    heading.hidden = edit.hidden = true;
    input.select();
  });
  input.addEventListener("keydown", (event) => { if (event.key === "Escape") close(); });
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    try {
      await api(`/api/nodes/${current.id}/label`, "PUT", { label: input.value });
      close();
      await refreshState();
    } catch (err) {
      notice(err.message);
    }
  });

  const update = (next) => {
    current = next;
    text.textContent = nodeName(next);
    edit.textContent = next.label ? "Edit label" : "Add label";
    edit.setAttribute("aria-label", `${edit.textContent} for node ${next.id}`);
  };
  update(node);
  return { box, update };
}

// ---------- overview

function createTile(node) {
  const status = el("span");
  const name = nameEditor(node, true);
  const readings = el("div", { class: "readings" });
  const fault = el("p", { class: "fault" });
  const since = el("p", { class: "small" });
  const strip = el("div", { class: "strip-wrap" });
  const id = el("span", {}, `Node ${node.id}`);
  const root = el("article", { class: "tile" },
    el("div", { class: "tile-top" }, status, id),
    name.box, readings, fault, since, strip);
  $("overview").append(root);
  return { status, id, name, readings, fault, since, strip };
}

function updateTile(tile, node) {
  showStatus(tile.status, node);
  tile.name.update(node);
  tile.id.hidden = !node.label; // without a label, the name already says this
  const known = state.metrics.filter((metric) => node.readings[metric.key]);
  tile.readings.replaceChildren(...known.map((metric) => {
    const value = node.readings[metric.key].value.toFixed(metric.decimals);
    return el("div", { class: "reading" },
      el("span", { class: "value" }, value), el("span", { class: "unit" }, metric.unit),
      el("span", { class: "what" }, metric.name));
  }));
  const stale = node.status !== "online" || node.faults.length > 0;
  tile.readings.classList.toggle("stale", stale);
  tile.fault.textContent = node.faults.length ? `Sensor fault: ${node.faults.join(", ")}` : "";
  tile.fault.hidden = !node.faults.length;

  const newest = Math.max(...known.map((metric) => node.readings[metric.key].ts));
  tile.since.textContent = sinceText(node) + (known.length && stale ? `. Last reading ${ago(newest)}.` : "");
}

/** Draws the last 24 hours of contact on each tile. */
async function refreshStrips() {
  if (!state) return;
  for (const node of state.nodes.filter((node) => node.found)) {
    const { from, to, timeline } = await api(`/api/nodes/${node.id}/history?range=24h`);
    const percent = timeline.online_percent;
    const label = percent === null ? "No contact checks in the last 24 hours"
      : `Online ${percent.toFixed(1)} % of the last 24 hours`;
    tiles.get(node.id)?.strip.replaceChildren(
      contactStrip(timeline.segments, from, to, label),
      el("div", { class: "strip-scale" }, el("span", {}, "24 hours ago"), el("span", {}, "now")));
  }
}

function contactStrip(segments, from, to, label) {
  const height = 10; // stretched to fit by the stylesheet
  const strip = svg("svg", { class: "strip", viewBox: `0 0 1000 ${height}`, preserveAspectRatio: "none", role: "img", "aria-label": label });
  const x = (t) => (1000 * (t - from)) / (to - from);
  strip.append(svg("rect", { class: "unknown", width: 1000, height }));
  // Draw offline last and at least 2 units wide, so a short dropout is never hidden.
  const order = { unknown: 0, online: 1, offline: 2 };
  for (const part of [...segments].sort((a, b) => order[a.status] - order[b.status])) {
    const width = Math.max(x(part.to) - x(part.from), 2);
    strip.append(svg("rect", { class: part.status, x: Math.min(x(part.from), 1000 - width), width, height }));
  }
  return strip;
}

// ---------- drill-down

function updateDetail(node) {
  if (!detailName) {
    detailName = nameEditor(node, false);
    $("detail-name").replaceChildren(detailName.box);
  }
  detailName.update(node);
  document.title = nodeName(node);

  const status = el("span");
  showStatus(status, node);
  const facts = [["Status", status], ["Time", sinceText(node)]];
  if (node.label) facts.unshift(["Node", String(node.id)]);
  const reply = node.last_reply;
  if (reply) {
    const reason = reply.reason ? ` (${reply.reason})` : "";
    facts.push(["Last reply", `${reply.outcome}${reason} to ${reply.command}, ${ago(reply.ts)}, took ${reply.latency_ms} ms`]);
  }
  for (const metric of state.metrics) {
    const reading = node.readings[metric.key];
    if (reading) facts.push([metric.name, `${withUnit(metric, reading.value)}, ${ago(reading.ts)}`]);
  }
  if (node.faults.length) facts.push(["Sensor fault", node.faults.join(", ")]);
  $("facts").replaceChildren(...facts.map(([term, value]) =>
    el("div", {}, el("dt", {}, term), el("dd", {}, value))));

  if (reply && reply.ts !== logStamp) {
    logStamp = reply.ts;
    refreshLog().catch(() => { logStamp = null; });
  }
}

async function refreshLog() {
  const id = detailId;
  const records = await api(`/api/nodes/${id}/commands`);
  if (id !== detailId) return;
  $("log").replaceChildren(records.length ? table(
    ["Time", "Command", "Reply", "Reason", "Response time"],
    records.map((record) => [
      dateTime(record.ts), record.command,
      el("td", record.outcome === "ACK" ? {} : { class: "failed" }, record.outcome),
      record.reason ?? "", `${record.latency_ms} ms`,
    ])) : el("p", { class: "empty" }, "No commands sent yet."));
}

const selectedRange = () => document.querySelector("input[name=range]:checked").value;

async function refreshHistory() {
  if (detailId === null) return;
  const request = ++historyRequest;
  $("history").classList.add("loading");
  try {
    const range = selectedRange();
    const history = await api(`/api/nodes/${detailId}/history?range=${range}`);
    // Ignore the answer if another node or range was chosen in the meantime.
    if (request !== historyRequest) return;
    shownHistory = { ...history, range };
    drawHistory();
  } finally {
    if (request === historyRequest) $("history").classList.remove("loading");
  }
}

function drawHistory() {
  if (!shownHistory || !state) return;
  const { series, timeline, from, to } = shownHistory;
  // Keep tables open across a refresh.
  const open = new Set([...document.querySelectorAll("#charts details[open]")].map((item) => item.dataset.key));

  $("charts").replaceChildren();
  for (const metric of state.metrics) {
    const { points, stats } = series[metric.key];
    const summary = el("p", { class: "stats" });
    if (stats) {
      for (const [name, value] of [["Min", stats.min], ["Average", stats.avg], ["Max", stats.max]]) {
        summary.append(el("span", {}, `${name} `, el("b", {}, withUnit(metric, value))));
      }
    }
    const panel = el("section", { class: "panel" },
      el("div", { class: "panel-head" }, el("h2", {}, metric.name), summary));
    $("charts").append(panel);
    if (!stats) {
      panel.append(el("p", { class: "empty" }, "No readings in this period."));
      continue;
    }
    const holder = el("div", { class: "chart" });
    const values = points.filter((point) => point.v !== null).reverse();
    const details = el("details", { "data-key": metric.key }, el("summary", {}, "Show values as a table"),
      el("div", {}, table(["Time", metric.name], values.map((point) => [dateTime(point.t), withUnit(metric, point.v)]))));
    details.open = open.has(metric.key);
    panel.append(holder, details);
    drawChart(holder, metric, points);
  }

  const percent = timeline.online_percent;
  $("uptime").replaceChildren(...(percent === null ? ["Not checked in this period"]
    : [el("span", {}, "Online ", el("b", {}, `${percent.toFixed(1)} %`), " of the time it was checked")]));
  $("timeline").replaceChildren(
    contactStrip(timeline.segments, from, to, "Contact over the selected period"),
    el("div", { class: "strip-scale" }, el("span", {}, dateTime(from)), el("span", {}, "now")));
  const names = { online: "Online", offline: "Offline", unknown: "Not checked" };
  $("timeline-table").replaceChildren(table(["From", "Status", "Lasted"],
    [...timeline.segments].reverse().map((part) => [dateTime(part.from), names[part.status], duration(part.to - part.from)])));
}

// ---------- chart

/** Round tick values covering min to max. */
function niceTicks(min, max, count = 4) {
  if (max - min < 1) [min, max] = [(min + max) / 2 - 0.5, (min + max) / 2 + 0.5];
  const rough = (max - min) / count;
  const power = 10 ** Math.floor(Math.log10(rough));
  const step = [1, 2, 5, 10].map((n) => n * power).find((n) => n >= rough);
  const ticks = [];
  for (let i = Math.floor(min / step); i <= Math.ceil(max / step); i++) ticks.push(i * step);
  return ticks;
}

/** Tick times on round local hours or days. */
function timeTicks(from, to, range, width) {
  const minutes = { "1h": width < 420 ? 20 : 10, "24h": width < 420 ? 360 : 180, "7d": width < 420 ? 2880 : 1440 }[range];
  const tick = new Date(from);
  tick.setHours(0, 0, 0, 0);
  const ticks = [];
  while (tick.getTime() < to) {
    if (tick.getTime() >= from) ticks.push(tick.getTime());
    // Setting local fields keeps ticks on round times when daylight saving changes.
    tick.setMinutes(tick.getMinutes() + minutes);
  }
  return ticks;
}

function drawChart(holder, metric, points) {
  const { from, to, range } = shownHistory;
  const width = Math.max(holder.clientWidth, 240);
  const height = 200;
  const plot = { left: 44, right: width - 10, top: 12, bottom: height - 24 };
  const values = points.filter((point) => point.v !== null);
  const ticks = niceTicks(Math.min(...values.map((p) => p.v)), Math.max(...values.map((p) => p.v)));
  const [low, high] = [ticks[0], ticks[ticks.length - 1]];
  const x = (t) => plot.left + ((plot.right - plot.left) * (t - from)) / (to - from);
  const y = (v) => plot.bottom - ((plot.bottom - plot.top) * (v - low)) / (high - low);

  const chart = svg("svg", {
    viewBox: `0 0 ${width} ${height}`, height, tabindex: "0", role: "img",
    "aria-label": `${metric.name} chart. Use the left and right arrow keys to read values.`,
  });
  const decimals = Math.max(0, -Math.floor(Math.log10(ticks[1] - ticks[0]) + 1e-9));
  for (const tick of ticks) {
    chart.append(svg("line", { class: "grid", x1: plot.left, x2: plot.right, y1: y(tick), y2: y(tick) }));
    chart.append(svg("text", { x: plot.left - 8, y: y(tick) + 4, "text-anchor": "end" }, tick.toFixed(decimals)));
  }
  for (const tick of timeTicks(from, to, range, width)) {
    const text = range === "7d" ? new Date(tick).toLocaleDateString([], { weekday: "short", day: "numeric" }) : clock(tick);
    const anchor = x(tick) < plot.left + 20 ? "start" : x(tick) > plot.right - 20 ? "end" : "middle";
    chart.append(svg("text", { x: x(tick), y: height - 6, "text-anchor": anchor }, text));
  }

  // One line per run of readings, with a break wherever there is no data.
  const runs = [[]];
  for (const point of points) {
    if (point.v === null) runs.push([]);
    else runs[runs.length - 1].push(point);
  }
  for (const run of runs.filter((run) => run.length)) {
    if (run.length === 1) {
      chart.append(svg("circle", { class: "dot", cx: x(run[0].t), cy: y(run[0].v), r: 4 }));
    } else {
      const path = run.map((p, i) => `${i ? "L" : "M"}${x(p.t).toFixed(1)} ${y(p.v).toFixed(1)}`).join("");
      chart.append(svg("path", { class: "data", d: path }));
    }
  }

  const cross = svg("line", { class: "cross", y1: plot.top, y2: plot.bottom });
  const dot = svg("circle", { class: "dot", r: 5 });
  const marker = svg("g", { visibility: "hidden" });
  marker.append(cross, dot);
  chart.append(marker);
  const tip = el("div", { class: "tip", role: "status" });
  tip.hidden = true;
  holder.replaceChildren(chart, tip);

  let selected = values.length - 1;
  const show = (index) => {
    selected = Math.min(Math.max(index, 0), values.length - 1);
    const point = values[selected];
    const px = x(point.t);
    cross.setAttribute("x1", px);
    cross.setAttribute("x2", px);
    dot.setAttribute("cx", px);
    dot.setAttribute("cy", y(point.v));
    marker.setAttribute("visibility", "visible");
    tip.replaceChildren(el("b", {}, withUnit(metric, point.v)), dateTime(point.t));
    tip.hidden = false;
    const left = px + 12 + tip.offsetWidth > width ? px - 12 - tip.offsetWidth : px + 12;
    tip.style.left = `${Math.max(left, 0)}px`;
  };
  const hide = () => {
    marker.setAttribute("visibility", "hidden");
    tip.hidden = true;
  };
  chart.addEventListener("pointermove", (event) => {
    const box = chart.getBoundingClientRect();
    const t = from + ((event.clientX - box.left - plot.left) / (plot.right - plot.left)) * (to - from);
    let nearest = 0;
    values.forEach((point, i) => { if (Math.abs(point.t - t) < Math.abs(values[nearest].t - t)) nearest = i; });
    show(nearest);
  });
  chart.addEventListener("pointerleave", hide);
  chart.addEventListener("focus", () => show(selected));
  chart.addEventListener("blur", hide);
  chart.addEventListener("keydown", (event) => {
    const step = { ArrowLeft: -1, ArrowRight: 1 }[event.key];
    if (!step) return;
    event.preventDefault();
    show(selected + step);
  });
}

// ---------- refreshing

function render() {
  const { gateway } = state;
  $("counts").replaceChildren(
    el("span", {}, `Found ${state.found}/${state.expected}`),
    el("span", {}, `${state.online} online`));
  $("gateway").textContent = gateway.connected ? `Gateway connected (${gateway.name})` : "Gateway not connected";
  $("banner").hidden = gateway.connected;
  if (!gateway.connected) {
    $("banner").textContent = gateway.error
      ? `The gateway isn't connected: ${gateway.error.replace(/\.$/, "")}. Check its USB cable. Nodes can't be checked until it is back; reconnecting is automatic.`
      : "Connecting to the gateway…";
  }
  for (const node of state.nodes) {
    if (!tiles.has(node.id)) tiles.set(node.id, createTile(node));
    updateTile(tiles.get(node.id), node);
  }
  const node = state.nodes.find((node) => node.id === detailId);
  if (node) updateDetail(node);
}

async function refreshState() {
  try {
    state = await api("/api/state");
  } catch {
    $("banner").hidden = false;
    $("banner").textContent = "Can't reach the dashboard program. Check that it is still running. The values below may be old.";
    return;
  }
  render();
}

const refreshSlow = () => (detailId === null ? refreshStrips() : refreshHistory()).catch(() => {});

function route() {
  const match = location.hash.match(/^#\/node\/(\d+)$/);
  const id = match ? Number(match[1]) : null;
  detailId = state?.nodes.some((node) => node.id === id) ? id : null;
  detailName = logStamp = shownHistory = null;
  $("charts").replaceChildren();
  $("log").replaceChildren();
  $("overview").hidden = detailId !== null;
  $("detail").hidden = detailId === null;
  document.title = "Nodes";
  if (state) render();
  refreshSlow();
  scrollTo(0, 0);
}

$("scan").addEventListener("click", (event) => whileBusy(event.target, "Scanning…", async () => {
  const result = await api("/api/scan", "POST");
  notice(`Scan finished. Found ${result.found} of ${result.expected} nodes, ${result.online} online.`);
  await refreshState();
  refreshSlow();
}));

$("ping").addEventListener("click", (event) => whileBusy(event.target, "Pinging…", async () => {
  const reply = await api(`/api/nodes/${detailId}/ping`, "POST");
  notice(`Ping: ${reply.outcome}${reply.reason ? ` (${reply.reason})` : ""}, took ${reply.latency_ms} ms.`);
  await refreshState();
}));

$("ranges").addEventListener("change", refreshSlow);
addEventListener("hashchange", route);
let resizeTimer;
addEventListener("resize", () => {
  clearTimeout(resizeTimer);
  resizeTimer = setTimeout(() => { if (detailId !== null) drawHistory(); }, 150);
});

(async () => {
  await refreshState();
  route();
  setInterval(async () => {
    const first = !state;
    await refreshState();
    if (first && state) route();
  }, STATE_MS);
  setInterval(refreshSlow, HISTORY_MS);
})();
