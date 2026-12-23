const LONG_EVENT_CHARS = 2400;

// Lightweight in-memory response cache for heavy read-only GET endpoints.
// Entries are keyed by (endpoint + query params + lastIndexedAt), so any new
// scan (which updates sources.last_scanned_at) produces fresh keys. The cache
// is cleared on Rescan, Discover and on every non-GET mutation.
const UI_API_CACHE_LIMIT = 32;
const uiApiCache = new Map();
// New reports that replace an older one on the screen. Each is used once.
const readyReports = new Map();

function clearUiApiCache() {
  uiApiCache.clear();
}

const GENERATION_MANIFEST_MARKER = "GENERATION_MANIFEST_JSON:";

function splitBenchmarkDescription(raw) {
  const text = String(raw || "");
  const idx = text.indexOf(GENERATION_MANIFEST_MARKER);
  if (idx === -1) return { description: text.trim(), manifest: null };
  const description = text.slice(0, idx).trim();
  const manifestText = text.slice(idx + GENERATION_MANIFEST_MARKER.length).trim();
  let manifest = null;
  try {
    manifest = JSON.parse(manifestText);
  } catch {
    manifest = null;
  }
  return { description, manifest };
}

function cleanBenchmarkDescription(raw) {
  return splitBenchmarkDescription(raw).description.replace("Executable Python stdlib capability benchmark (capability_executable); separate from structured JSON reasoning suites.", "Five small Python tasks. Unit tests check every answer.");
}

let hourlyReq = 0;

// "2026-12-20 14:00" in the viewer's time zone. Sorts as text.
function localHourKey(date) {
  const two = (n) => String(n).padStart(2, "0");
  return `${date.getFullYear()}-${two(date.getMonth() + 1)}-${two(date.getDate())} ${two(date.getHours())}:00`;
}

// Every hour from the first to the last key. When `from` and `to` are given
// (the rolling 24 hour window), every hour between them is included so empty
// hours appear as zero values.
function hourRange(keys, from, to) {
  const out = new Set();
  const startMs = from ? new Date(from).getTime() : NaN;
  const endMs = to ? new Date(to).getTime() : NaN;
  if (Number.isFinite(startMs) && Number.isFinite(endMs) && endMs >= startMs) {
    // Step in absolute time so daylight-saving changes cannot loop or skip.
    for (let t = startMs; t <= endMs; t += 3600000) {
      out.add(localHourKey(new Date(t)));
    }
  }
  const sorted = Array.from(keys).sort();
  if (!out.size && sorted.length < 2) return sorted;
  if (!out.size) {
    const end = new Date(sorted[sorted.length - 1].replace(" ", "T")).getTime();
    for (let t = new Date(sorted[0].replace(" ", "T")).getTime(); t <= end; t += 3600000) {
      out.add(localHourKey(new Date(t)));
    }
  }
  sorted.forEach((key) => out.add(key));
  return Array.from(out).sort();
}

function uiApiCacheUrl(endpoint, params) {
  if (!params) return endpoint;
  const query = params instanceof URLSearchParams ? params.toString() : String(params || "");
  return query ? endpoint + "?" + query : endpoint;
}

async function fetchJson(url, options) {
  return (await fetchOk(url, options)).json();
}

async function fetchOk(url, options) {
  const method = options && options.method ? String(options.method).toUpperCase() : "GET";
  if (method !== "GET") clearUiApiCache();
  const res = await fetch(url, options);
  if (!res.ok) {
    let message = res.status + " " + res.statusText;
    try {
      const text = await res.text();
      if (text) message = text.slice(0, 240);
      const reason = JSON.parse(text)?.error;
      if (typeof reason === "string" && reason) message = reason;
    } catch {}
    throw new Error(message);
  }
  return res;
}

function escapeHtml(value) {
  return String(value)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

function pluralize(count, singular, plural = null) {
  const n = Number(count ?? 0);
  const word = Math.abs(n) === 1 ? singular : (plural || singular + "s");
  return formatNumber(n) + " " + word;
}

function decodeHeadingText(value) {
  return String(value ?? "")
    .replace(/&lt;/gi, "<")
    .replace(/&gt;/gi, ">")
    .replace(/&quot;/gi, '"')
    .replace(/&#39;|&apos;/gi, "'")
    .replace(/&amp;/gi, "&")
    .replace(/`+/g, "")
    .trim();
}

function cssVar(name) {
  return getComputedStyle(document.documentElement).getPropertyValue(name).trim();
}

function parseHash() {
  const raw = location.hash.replace(/^#\/?/, "");
  const [pathPart, queryPart = ""] = raw.split("?");
  const segments = pathPart.split("/").filter(Boolean);
  return { segments, params: new URLSearchParams(queryPart) };
}

function formatNumber(n) {
  if (n === null || n === undefined || Number.isNaN(Number(n))) return "—";
  return Number(n).toLocaleString();
}

function formatCompact(n) {
  if (n === null || n === undefined || Number.isNaN(Number(n))) return "—";
  const v = Number(n);
  const abs = Math.abs(v);
  if (abs >= 1e9) return (v / 1e9).toFixed(2) + "B";
  if (abs >= 1e6) return (v / 1e6).toFixed(1) + "M";
  if (abs >= 1e3) return (v / 1e3).toFixed(1) + "K";
  return String(v);
}

function formatUsd(n) {
  if (n === null || n === undefined || Number.isNaN(Number(n))) return "—";
  return "$" + Number(n).toLocaleString(undefined, { minimumFractionDigits: 2, maximumFractionDigits: 2 });
}

function parseDate(iso) {
  if (!iso) return null;
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? null : d;
}

function formatShortDate(iso) {
  if (!iso) return "—";
  const d = parseDate(iso);
  if (!d) return String(iso).slice(0, 16);
  return d.toLocaleString(undefined, { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
}

function formatFullDate(iso) {
  if (!iso) return "—";
  const d = parseDate(iso);
  if (!d) return String(iso).slice(0, 19);
  return d.toLocaleString(undefined, { year: "numeric", month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
}

function formatTime(iso) {
  if (!iso) return "";
  const d = parseDate(iso);
  if (!d) return String(iso).slice(11, 19);
  return d.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit", second: "2-digit" });
}

function formatRelativeShort(iso) {
  if (!iso) return "";
  const d = parseDate(iso);
  if (!d) return String(iso).slice(0, 19);
  const diff = Date.now() - d.getTime();
  if (diff < 0 || diff < 60_000) return "just now";
  const mins = Math.floor(diff / 60_000);
  if (mins < 60) return `${mins} min ago`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return `${hours} hr ago`;
  const days = Math.floor(hours / 24);
  if (days < 14) return `${days} d ago`;
  return d.toLocaleDateString(undefined, { month: "short", day: "numeric", year: "numeric" });
}

function formatRelative(iso) {
  if (!iso) return "—";
  const short = formatRelativeShort(iso);
  return short ? "Last scanned " + short : "—";
}

function isoDayUTC(date) {
  return date.toISOString().slice(0, 10);
}

const DATE_RANGE_LABELS = {
  today: "Today",
  yesterday: "Yesterday",
  "24h": "Last 24 hours",
  "7d": "Last 7 days",
  "30d": "Last 30 days",
  "90d": "Last 90 days",
  "180d": "Last 180 days",
  "365d": "Last 365 days",
  "1y": "Last 365 days",
  this_month: "This month",
  previous_month: "Previous month",
  this_year: "This year",
  all: "All time",
  custom: "Custom range",
};

function normalizeDateRangeKind(kind) {
  const k = String(kind || "all").trim().toLowerCase();
  if (k === "1y") return "365d";
  if (DATE_RANGE_LABELS[k]) return k;
  return "all";
}

function resolveDateRangeDates(kind, customFrom, customTo) {
  const k = normalizeDateRangeKind(kind);
  const now = new Date();
  const today = new Date(Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), now.getUTCDate()));
  const shift = (days) => {
    const d = new Date(today.getTime());
    d.setUTCDate(d.getUTCDate() + days);
    return d;
  };
  let from = null;
  let to = null;
  if (k === "today") {
    from = today;
    to = today;
  } else if (k === "yesterday") {
    from = shift(-1);
    to = shift(-1);
  } else if (k === "24h") {
    // Day-level approximation; the backend narrows this to the exact hour.
    from = shift(-1);
    to = today;
  } else if (k === "7d") {
    from = shift(-6);
    to = today;
  } else if (k === "30d") {
    from = shift(-29);
    to = today;
  } else if (k === "90d") {
    from = shift(-89);
    to = today;
  } else if (k === "180d") {
    from = shift(-179);
    to = today;
  } else if (k === "365d") {
    from = shift(-364);
    to = today;
  } else if (k === "this_month") {
    from = new Date(Date.UTC(today.getUTCFullYear(), today.getUTCMonth(), 1));
    to = today;
  } else if (k === "previous_month") {
    const firstThis = new Date(Date.UTC(today.getUTCFullYear(), today.getUTCMonth(), 1));
    to = new Date(firstThis.getTime() - 86400000);
    from = new Date(Date.UTC(to.getUTCFullYear(), to.getUTCMonth(), 1));
  } else if (k === "this_year") {
    from = new Date(Date.UTC(today.getUTCFullYear(), 0, 1));
    to = today;
  } else if (k === "custom") {
    from = customFrom ? new Date(customFrom + "T00:00:00Z") : null;
    to = customTo ? new Date(customTo + "T00:00:00Z") : null;
    if (from && to && from > to) {
      const t = from;
      from = to;
      to = t;
    }
  }
  return {
    kind: k,
    from: from ? isoDayUTC(from) : null,
    to: to ? isoDayUTC(to) : null,
  };
}

function dateRangeParamsFromState(dateRange) {
  const params = new URLSearchParams();
  const kind = normalizeDateRangeKind(dateRange?.kind);
  params.set("range", kind);
  if (kind === "custom") {
    if (dateRange.from) params.set("from", dateRange.from);
    if (dateRange.to) params.set("to", dateRange.to);
  }
  return params;
}

function formatDateOnly(iso) {
  if (!iso) return "—";
  return String(iso).slice(0, 10);
}

function formatDaysSince(days) {
  if (days === null || days === undefined) return "—";
  const n = Number(days);
  if (n <= 0) return "today";
  if (n === 1) return "1 day ago";
  return `${n} days ago`;
}

function formatBucketLabel(start, granularity) {
  if (!start) return "";
  const d = new Date(start + (start.length > 10 ? "" : "T00:00:00Z"));
  if (granularity === "hour") {
    const hh = start.slice(11, 16);
    return `${start.slice(0, 10)} ${hh}`;
  }
  if (granularity === "month") {
    const date = new Date(start.slice(0, 10) + "T00:00:00Z");
    if (Number.isNaN(date.getTime())) return start.slice(0, 7);
    return date.toLocaleDateString(undefined, { month: "short", year: "numeric", timeZone: "UTC" });
  }
  if (Number.isNaN(d.getTime())) return start;
  if (granularity === "week") {
    return "Week of " + d.toLocaleDateString(undefined, { month: "short", day: "numeric", timeZone: "UTC" });
  }
  return d.toLocaleDateString(undefined, { month: "short", day: "numeric", timeZone: "UTC" });
}

// Colors of the agents, the same ones T3 Code uses where it has the agent.
const AGENT_COLORS = {
  claude_code: "#d97757",
  antigravity: "#8c7bd1",
  opencode: "#5b9bbd",
  pi: "#4d9f8a",
  cursor: "#8b8b8b",
  gemini_cli: "#c9a03a",
  deepseek_dsh: "#4f74d9",
  copilot_cli: "#b3609b",
  hermes: "#7f8f3f",
  mistral_vibe: "#e5484d",
};

function agentColor(source) {
  return source === "codex_cli" ? cssVar("--text") : AGENT_COLORS[source] || "#738499";
}

function savedChartStyle() {
  try {
    return localStorage.getItem("palinex-chart-style") === "lines" ? "lines" : "bars";
  } catch {
    return "bars";
  }
}

// Time step for a period: short ones by day, long ones by week or month.
function stepForDays(days) {
  if (!Array.isArray(days) || days.length < 2) return "daily";
  const span = (new Date(days[days.length - 1]) - new Date(days[0])) / 86400000 + 1;
  if (!(span > 92)) return "daily";
  return span <= 400 ? "weekly" : "monthly";
}

// One series of a usage chart. Bars stack, so their height is the total.
// Lines each start at zero, as in T3 Code; only shares of 100% stack.
function chartSeries(style, { name, color, data, share = false }) {
  const common = { name, data, itemStyle: { color }, emphasis: { disabled: true } };
  if (style === "bars") {
    return { ...common, type: "bar", stack: "usage", barMaxWidth: 36, barCategoryGap: "22%" };
  }
  return {
    ...common,
    type: "line",
    stack: share ? "usage" : undefined,
    smooth: 0.35,
    smoothMonotone: "x",
    symbol: "circle",
    // A single point has no line, so show the point itself.
    showSymbol: data.length === 1,
    symbolSize: 6,
    lineStyle: { width: 2, color },
    areaStyle: { opacity: share ? 0.34 : 0.12, color },
  };
}

/** Round the top of each stacked bar. */
function roundBarTops(series) {
  const totals = (series[0]?.data || []).map((_, i) => series.reduce((sum, s) => sum + s.data[i], 0));
  const visible = Math.max(0, ...totals) / 100;
  totals.forEach((_, i) => {
    const top = series.findLast((s) => s.data[i] > visible);
    if (top) top.data[i] = { value: top.data[i], itemStyle: { borderRadius: [4, 4, 0, 0] } };
  });
}

function chartPointer(style, color) {
  return style === "bars"
    ? { type: "shadow", shadowStyle: { color, opacity: 0.12 } }
    : { type: "line", lineStyle: { color, type: "solid" } };
}

function bucketMetricValue(bucket, metric) {
  if (!bucket) return 0;
  if (metric === "sessions") return Number(bucket.sessions || 0);
  if (metric === "tokens") return Number(bucket.tokens || 0);
  if (metric === "tokens_with_cache") {
    return Number(bucket.tokens || 0) + Number(bucket.cache_tokens || 0);
  }
  if (metric === "cost") return Number(bucket.cost_usd || 0);
  if (metric === "tool_calls") return Number(bucket.tool_calls || 0);
  if (metric === "active_projects") return Number(bucket.active_projects || 0);
  if (metric === "corrections") return Number(bucket.corrections || 0);
  if (metric === "errors") return Number(bucket.errors || 0);
  return 0;
}

function formatEvolutionValue(value, metric, axis = false) {
  const v = Number(value || 0);
  if (metric === "cost") return formatUsd(v);
  if (metric === "tokens" || metric === "tokens_with_cache") {
    return axis ? formatCompact(v) : formatNumber(Math.round(v));
  }
  if (axis) return formatCompact(v);
  return formatNumber(Math.round(v));
}

function formatDayShort(day) {
  if (!day) return "";
  const d = new Date(day + "T00:00:00");
  if (Number.isNaN(d.getTime())) return day;
  return d.toLocaleDateString(undefined, { month: "short", day: "numeric" });
}

// Lucide icons (lucide-static 0.564.0, ISC license) — stroke-based and inherit
// text color. Path data mirrors the T3 Code UI report (section 2.2); the SVG
// sprite symbols in index.html use the same paths, so keep the two in sync.
const ICON_PATHS = {
  "search": '<circle cx="11" cy="11" r="8"/><path d="m21 21-4.34-4.34"/>',
  "x": '<path d="M18 6 6 18"/><path d="m6 6 12 12"/>',
  "check": '<path d="M20 6 9 17l-5-5"/>',
  "plus": '<path d="M5 12h14"/><path d="M12 5v14"/>',
  "minus": '<path d="M5 12h14"/>',
  "chevron-down": '<path d="m6 9 6 6 6-6"/>',
  "chevron-right": '<path d="m9 18 6-6-6-6"/>',
  "chevron-left": '<path d="m15 18-6-6 6-6"/>',
  "chevron-up": '<path d="m18 15-6-6-6 6"/>',
  "arrow-right": '<path d="M5 12h14"/><path d="m12 5 7 7-7 7"/>',
  "arrow-left": '<path d="m12 19-7-7 7-7"/><path d="M19 12H5"/>',
  "arrow-up-right": '<path d="M7 7h10v10"/><path d="M7 17 17 7"/>',
  "external-link": '<path d="M15 3h6v6"/><path d="M10 14 21 3"/><path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"/>',
  "settings": '<path d="M9.671 4.136a2.34 2.34 0 0 1 4.659 0 2.34 2.34 0 0 0 3.319 1.915 2.34 2.34 0 0 1 2.33 4.033 2.34 2.34 0 0 0 0 3.831 2.34 2.34 0 0 1-2.33 4.033 2.34 2.34 0 0 0-3.319 1.915 2.34 2.34 0 0 1-4.659 0 2.34 2.34 0 0 0-3.32-1.915 2.34 2.34 0 0 1-2.33-4.033 2.34 2.34 0 0 0 0-3.831A2.34 2.34 0 0 1 6.35 6.051a2.34 2.34 0 0 0 3.319-1.915"/><circle cx="12" cy="12" r="3"/>',
  "trash-2": '<path d="M10 11v6"/><path d="M14 11v6"/><path d="M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6"/><path d="M3 6h18"/><path d="M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"/>',
  "refresh-cw": '<path d="M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8"/><path d="M21 3v5h-5"/><path d="M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16"/><path d="M8 16H3v5"/>',
  "folder": '<path d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"/>',
  "activity": '<path d="M22 12h-2.48a2 2 0 0 0-1.93 1.46l-2.35 8.36a.25.25 0 0 1-.48 0L9.24 2.18a.25.25 0 0 0-.48 0l-2.35 8.36A2 2 0 0 1 4.49 12H2"/>',
  "bar-chart-3": '<path d="M3 3v16a2 2 0 0 0 2 2h16"/><path d="M18 17V9"/><path d="M13 17V5"/><path d="M8 17v-3"/>',
  "circle-alert": '<circle cx="12" cy="12" r="10"/><line x1="12" x2="12" y1="8" y2="12"/><line x1="12" x2="12.01" y1="16" y2="16"/>',
  "info": '<circle cx="12" cy="12" r="10"/><path d="M12 16v-4"/><path d="M12 8h.01"/>',
  "panel-left": '<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M9 3v18"/>',
  "menu": '<path d="M4 5h16"/><path d="M4 12h16"/><path d="M4 19h16"/>',
  "calendar": '<path d="M8 2v4"/><path d="M16 2v4"/><rect width="18" height="18" x="3" y="4" rx="2"/><path d="M3 10h18"/>',
  "clock": '<circle cx="12" cy="12" r="10"/><path d="M12 6v6l4 2"/>',
  "zap": '<path d="M4 14a1 1 0 0 1-.78-1.63l9.9-10.2a.5.5 0 0 1 .86.46l-1.92 6.02A1 1 0 0 0 13 10h7a1 1 0 0 1 .78 1.63l-9.9 10.2a.5.5 0 0 1-.86-.46l1.92-6.02A1 1 0 0 0 11 14z"/>',
  "database": '<ellipse cx="12" cy="5" rx="9" ry="3"/><path d="M3 5v14a9 3 0 0 0 18 0V5"/><path d="M3 12a9 3 0 0 0 18 0"/>',
};

// Returns an inline SVG string for the named lucide icon, or "" when unknown.
// `cls` is appended to the base "lucide-icon" class for contextual sizing,
// e.g. icon('check', 'icon-sm'). Usable from Alpine via x-html="icon('check')".
function icon(name, cls = "") {
  const paths = ICON_PATHS[name];
  if (!paths) return "";
  return (
    '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" ' +
    'stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" class="lucide-icon ' + cls + '" aria-hidden="true">' +
    paths +
    "</svg>"
  );
}

function classificationLabel(value) {
  const v = String(value || "observed").trim().toLowerCase();
  if (v === "inferred") return "Inferred";
  if (v === "verified") return "Verified";
  return "Observed";
}

function classificationClass(value) {
  const v = String(value || "observed").trim().toLowerCase();
  if (v === "inferred") return "classification-inferred";
  if (v === "verified") return "classification-verified";
  return "classification-observed";
}

function roleLabel(role) {
  if (!role) return "Event";
  const r = String(role).toLowerCase();
  if (r === "user") return "User";
  if (r === "assistant") return "Assistant";
  if (r === "tool") return "Tool";
  if (r === "system") return "System";
  return r.charAt(0).toUpperCase() + r.slice(1);
}

// Each family drifts between neighboring hues: Claude is gold, coral and rose,
// Gemini is sky, blue and violet. Versions that follow each other are far apart.
const MODEL_COLORS = {
  dark: {
    claude: ["#f4795b", "#ffb84d", "#ffb3a0", "#b4639a", "#e0527a", "#e08a2e", "#b8433d"],
    gemini: ["#4a63d9", "#5b8cff", "#a7b8ff", "#45c4f0", "#8b7bff"],
    openai: ["#2bb3a3", "#a5d65a", "#3ecf8e", "#7fe0c0", "#1f8a63"],
    deepseek: ["#2aa7b8", "#7fdbe0", "#1c7480"],
    open: ["#b07cff", "#e07ad0", "#7f5bd6", "#d9a8f5", "#a8559c"],
    other: ["#4a4f58", "#8a919d", "#b5bbc5"],
  },
  light: {
    claude: ["#ec6a49", "#f2a01f", "#f59a86", "#a8558d", "#d6406b", "#c9741a", "#a63a34"],
    gemini: ["#3f55cf", "#4478f5", "#8c9ff5", "#1fa9db", "#7563f0"],
    openai: ["#1f9c8e", "#86bd35", "#27b575", "#5cc7a4", "#17734f"],
    deepseek: ["#1b8fa0", "#58c0c8", "#155f6a"],
    open: ["#9a5ff0", "#cf5cbd", "#6a45c2", "#bd85e0", "#8f4085"],
    other: ["#c3c8d0", "#7d8592", "#a0a7b3"],
  },
};

// Where each line starts in its family, so that lines people use together get
// different colors. The first word found in the name counts.
const MODEL_LINE_START = {
  claude: { opus: 3, fable: 4, sonnet: 0, haiku: 2 },
  gemini: { neon: 0, hydrogen: 2, helium: 3, pro: 1, flash: 0 },
  openai: { mini: 1, luna: 2, gpt: 0 },
};

const FAMILY_LABELS = {
  claude: "Claude",
  gemini: "Gemini",
  openai: "OpenAI",
  deepseek: "DeepSeek",
  open: "Open models",
  other: "Other",
};

function modelFamily(name) {
  const m = String(name || "").toLowerCase();
  if (/(claude|opus|sonnet|haiku|fable)/.test(m)) return "claude";
  if (/(gemini|hydrogen|neon)/.test(m)) return "gemini";
  // Keep in sync with model_family() in src/analytics.rs (bare substrings).
  if (/(gpt|codex|o1|o3|o4)/.test(m)) return "openai";
  if (m.includes("deepseek")) return "deepseek";
  if (/(minimax|qwen|llama|kimi|mistral|openrouter|space-bunny|muse|beam|auto)/.test(m)) return "open";
  return "other";
}

function modelHash(name) {
  let hash = 2166136261;
  for (const char of name) hash = Math.imul(hash ^ char.charCodeAt(0), 16777619);
  return hash >>> 0;
}

/** The model without its provider and effort level. */
function baseModel(name) {
  return String(name || "Other")
    .replace(/^.*\//, "")
    .replace(/(-(tiered|minimal|low|medium|high|xhigh|thinking|preview|n|h))+$/i, "");
}

/** Models of one family side by side, in the order they came. */
function groupModels(names) {
  const families = [...new Set(names.map(modelFamily))];
  return families.flatMap((family) => names.filter((name) => modelFamily(name) === family));
}

function familyPalette(family) {
  const colors = MODEL_COLORS[document.documentElement.dataset.theme === "dark" ? "dark" : "light"];
  return colors[family] || colors.other;
}

// The color depends only on the name, so a new model never repaints the others.
// Each next version takes the next color of its family.
function modelColor(name) {
  const key = baseModel(name).toLowerCase();
  const family = modelFamily(key);
  const palette = familyPalette(family);
  if (key === "other") return palette[0];
  const [, major = 0, minor = 0] = key.match(/(\d{1,2})(?:[.-](\d{1,2}))?(?!\d)/) || [];
  const starts = MODEL_LINE_START[family] || {};
  const known = Object.keys(starts).find((word) => key.includes(word));
  const start = known ? starts[known] : modelHash(key.replace(/[^a-z]+/g, " ").trim());
  return palette[(start + 4 * Number(major) + Number(minor)) % palette.length];
}

function familyColor(family) {
  return familyPalette(family)[0];
}

function familyLabel(family) {
  return FAMILY_LABELS[family] || FAMILY_LABELS.other;
}

const HARNESS_NAMES = {
  "claude-code": "Claude Code",
  codex: "Codex",
  antigravity: "Antigravity",
  opencode: "OpenCode",
  vibe: "Vibe",
  "gemini-cli": "Gemini CLI",
};


function palinexApp() {
  const charts = {
    daily: null,
    observer: null,
    observedEl: null,
    evolution: null,
    evolutionObserver: null,
    evolutionObservedEl: null,
  };
  let searchDebounce = null;
  let paletteDebounce = null;
  let searchReq = 0;
  let paletteReq = 0;
  let sessionsReq = 0;
  let detailReq = 0;
  let ravenEvalReq = 0;
  let overviewReq = 0;
  let homeDetailReq = 0;
  let evolutionReq = 0;
  let insightsReq = 0;
  let insightDetailReq = 0;
  let insightSessionsReq = 0;
  let opportunitiesReq = 0;
  let semanticReq = 0;
  let dataQualityReq = 0;
  let semanticJobTimer = null;
  let arenaPollTimer = null;
  let abPollTimer = null;
  let backgroundScanTimer = null;
  let isClosed = false;
  let handoffCopiedTimer = null;
  let toastTimer = null;
  let trendCompareReq = 0;
  let hashHandler = null;
  let nowTimer = null;

  let initialTheme = "dark";
  let initialCollapsed = false;
  let initialDateRange = { kind: "all", from: "", to: "" };
  let initialCompareMode = "previous";
  let initialNextCards = true;
  let initialGuide = true;
  let initialLocalExec = false;
  try {
    const savedTheme = localStorage.getItem("palinex-theme");
    if (savedTheme === "light" || savedTheme === "dark") initialTheme = savedTheme;
    initialCollapsed = localStorage.getItem("palinex-sidebar") === "collapsed";
    initialNextCards = localStorage.getItem("palinex-next-cards") !== "hidden";
    initialGuide = localStorage.getItem("palinex-guide") !== "hidden";
    initialLocalExec = localStorage.getItem("palinex-allow-local-exec") === "yes";
    const savedRange = JSON.parse(localStorage.getItem("palinex-date-range") || "null");
    // Only periods that have a button; older versions offered more.
    if (["24h", "7d", "30d", "90d", "365d"].includes(savedRange?.kind)) {
      initialDateRange.kind = savedRange.kind;
    }
    const savedCompare = localStorage.getItem("palinex-compare");
    if (["none", "previous", "previous_month", "previous_year"].includes(savedCompare)) {
      initialCompareMode = savedCompare;
    }
  } catch {}

  return {
    theme: initialTheme,
    sidebarCollapsed: initialCollapsed,
    sidebarMobileOpen: false,
    view: "home",
    activityTab: "trends",
    trendsLoading: false,
    trendsShown: false,
    trendsError: "",
    experimentsTab: "runs",
    settingsTab: "sources",
    insightsSection: "insights",
    selectedProjectId: null,
    projectTab: "intelligence",
    projectIntel: null,
    projectIntelLoading: false,
    projectIntelError: "",
    projectAbandoned: [],
    projectAbandonedLoading: false,
    projectAbandonedError: "",
    projectSessions: [],
    projectSessionsFor: null,
    projectAbandonedFor: null,
    projectSessionsLoading: false,
    projectSessionsError: "",
    projectHandoff: null,
    projectHandoffLoading: false,
    projectHandoffError: "",
    handoffBudget: "standard",
    handoffCopied: false,
    handoffTask: "",
    projectMemory: [],
    projectMemoryLoading: false,
    projectMemoryError: "",
    homeRemediation: [],
    homeRemediationLoading: false,
    homeRemediationBusy: false,
    recallResults: [],
    memoryDraftBusy: false,
    memoryMachineLocal: "",
    homeIntel: null,
    homeIntelLoading: false,
    homeIntelError: "",
    homeIntelProjectId: null,
    homeHandoffBusy: false,
    homeDetailKey: "",
    homeDetailSessions: [],
    homeDetailSessionsLoading: false,
    homeDetailSessionsError: "",
    nowTick: Date.now(),
    nextCardsOn: initialNextCards,
    guideOn: initialGuide,
    // Long lists that the user opened, by name.
    openLists: {},
    harnesses: [],
    harnessesLoading: false,
    harnessesLoaded: false,
    modelsTouched: false,
    trendComparison: null,
    trendComparisonNote: "",
    doctorCount: null,
    doctorTop: "",
    doctorShowAll: false,
    diagnosticsReport: null,
    diagnosticsLoading: false,
    diagnosticsError: "",
    diagnosticsProjectId: "",
    pythonExecName: "",
    pythonExecBusy: false,
    pythonExecError: "",
    pythonExecNotice: "",

    status: null,
    statusLoading: false,
    statusError: "",

    overview: null,
    overviewLoading: false,
    overviewError: "",
    overviewKey: "",
    dateRange: initialDateRange,
    customFrom: initialDateRange.from || "",
    customTo: initialDateRange.to || "",
    compareMode: initialCompareMode,
    usageMetric: "cost",
    usageBreakdown: "model",
    overviewKey: "",
    chartMode: "total",
    chartGrouping: "agent",
    chartStyle: savedChartStyle(),
    hourlyUsage: null,
    hourlyLoading: false,
    hourlyError: "",
    sourceBusy: "",
    sourceRemoveConfirm: "",
    hiddenChartModels: {},
    modelSort: "cost",
    modelFamilyFilter: "all",
    modelsExpanded: false,

    projects: [],
    projectsLoaded: false,
    projectsLoading: false,
    projectsError: "",
    projectsExpanded: false,
    sidebarProjectLimit: 6,
    projectSortKey: "estimated_cost_usd",
    projectSortDir: "desc",
    removedProjects: [],
    removedProjectsLoading: false,
    removeProjectTarget: null,
    removeProjectBusy: false,
    removeProjectError: "",

    sessions: [],
    sessionsLoading: false,
    sessionsError: "",
    sessionLimit: 50,
    sessionOffset: 0,
    hasMore: false,
    loadedSessionsKey: null,
    sessionText: "",
    sessionSort: "",
    sessionFilter: {
      source: "",
      projectId: null,
      quality: "",
      from: "",
      to: "",
    },
    sessionReturnHash: "",
    selectedSessionId: null,
    selectedSession: null,
    sessionDetailLoading: false,
    sessionDetailError: "",
    sessionEventLimit: 250,
    sessionEventOffset: 0,
    sessionEventTotal: 0,
    sessionEventsHasMore: false,
    expandedEvents: {},
    sessionRavenEval: null,
    sessionRavenEvalModel: "",
    sessionRavenError: "",
    sessionRavenHighRiskBlocked: false,
    sessionRavenBusy: false,
    sessionRavenEvidenceOpen: false,
    sessionRavenShowAllEvidence: false,

    desktopApp: null,
    desktopBusy: false,
    priceSettings: null,
    priceBusy: false,
    priceError: "",
    fireworksSettings: null,
    fireworksApiKey: "",
    fireworksModel: "",
    fireworksBusy: false,
    fireworksError: "",
    fireworksNotice: "",

    openrouterSettings: null,
    openrouterLoading: false,
    openrouterError: "",
    openrouterApiKey: "",
    openrouterBaseUrl: "https://openrouter.ai/api/v1",
    openrouterTrajectoryModel: "langchain/raven-1:free",
    openrouterChatModel: "",
    openrouterSaveBusy: false,
    openrouterSaveError: "",
    openrouterSaveNotice: "",
    openrouterTestBusy: false,
    openrouterTestResult: null,
    openrouterTestError: "",
    openrouterClearBusy: false,
    openrouterModelChoices: [
      { value: "langchain/raven-1:free", label: "langchain/raven-1:free (Free · 5M ctx)" },
      { value: "langchain/raven-1", label: "langchain/raven-1 (Paid)" },
    ],

    searchQuery: "",
    searchState: "initial",
    searchError: "",
    lastSearchQuery: "",
    searchResults: [],
    searchSelectedIndex: 0,
    workProjectsResults: [],
    workFilterSource: "",
    workFilterModel: "",
    workFilterProject: "",
    workFilterFrom: "",
    workFilterTo: "",
    workFilters: { sources: [], models: [] },
    workFiltersLoaded: false,

    searchPaletteOpen: false,
    paletteQuery: "",
    paletteState: "initial",
    paletteError: "",
    lastPaletteQuery: "",
    paletteResults: [],
    paletteProjectResults: [],
    paletteFixResults: [],
    paletteSelectedIndex: 0,

    sourcePathsOpen: {},

    dataQuality: null,
    dataQualityLoading: false,
    dataQualityError: "",
    recomputing: false,

    evolution: null,
    evolutionLoading: false,
    evolutionError: "",
    evolutionMetric: "tokens_with_cache",
    evolutionBreakdown: "family",
    evolutionMode: "stacked",
    harnessAttribution: null,
    harnessAttributionLoading: false,
    harnessAttributionError: "",
    hiddenEvolutionSeries: {},
    selectedEvolutionModel: null,
    projectLifecycleFilter: "all",

    insights: [],
    insightsLoading: false,
    insightsError: "",
    insightCategory: "all",
    insightProjectId: "",
    insightSource: "",
    expandedInsights: {},
    selectedInsightId: null,
    insightDetail: null,
    insightDetailLoading: false,
    insightDetailError: "",
    insightDetailTab: "supporting",
    insightSessions: null,
    insightSessionsLoading: false,
    insightSessionsError: "",
    insightSessionsFrom: "",
    insightSessionsTo: "",
    insightCategories: [
      { value: "all", label: "All" },
      { value: "Activity", label: "Activity" },
      { value: "Models", label: "Models" },
      { value: "Projects", label: "Projects" },
      { value: "Efficiency", label: "Efficiency" },
      { value: "Data quality", label: "Data quality" },
    ],

    opportunities: null,
    opportunitiesLoading: false,
    opportunitiesError: "",
    opportunitySection: "all",
    selectedOpportunityId: null,
    opportunityProjectId: "",
    opportunitySource: "",

    semanticStatus: null,
    semanticLoading: false,
    semanticError: "",
    semanticNotice: "",
    semanticTab: "status",
    semanticSelectionType: "all",
    semanticDays: 30,
    semanticFrom: "",
    semanticTo: "",
    semanticLimit: 20,
    semanticMinToolCalls: "",
    semanticMinErrors: "",
    semanticMinCost: "",
    semanticBefore: "",
    semanticPreview: null,
    semanticPreviewLoading: false,
    semanticPreviewError: "",
    semanticTasks: [],
    semanticTasksLoading: false,
    semanticTasksError: "",
    semanticTaskOutbound: null,
    semanticTaskOutboundKey: "",
    semanticTaskOutboundLoading: false,
    semanticTaskOutboundError: "",
    semanticJobs: [],
    semanticJobsLoading: false,
    semanticJobsError: "",
    semanticActiveJob: null,
    semanticStartBusy: false,
    semanticStartError: "",
    semanticFindings: [],
    semanticFindingsLoading: false,
    semanticFindingsError: "",
    semanticFindingsBusy: false,
    semanticRebuildBusy: false,
    semanticDemoBusy: false,
    semanticDemo: null,
    semanticDemoError: "",

    optimizerTabOptions: [
      { key: "context", label: "Context" },
      { key: "instructions", label: "Instructions" },
      { key: "handoffs", label: "Handoffs" },
      { key: "history", label: "History" },
    ],
    optimizerArtifactOptions: [
      { key: "repo_map", label: "REPO_MAP.md" },
      { key: "agents_md", label: "AGENTS.md" },
      { key: "claude_md", label: "CLAUDE.md" },
      { key: "troubleshooting_md", label: "TROUBLESHOOTING.md" },
      { key: "handoff_md", label: "HANDOFF.md" },
    ],
    optimizerBudgetOptions: [
      { key: "compact", label: "Compact ~500" },
      { key: "standard", label: "Standard ~1.5k" },
      { key: "detailed", label: "Detailed ~4k" },
    ],
    optimizerProjectId: null,
    optimizerTab: "context",
    optimizerArtifactType: "repo_map",
    optimizerBudget: "standard",
    optimizerAllowCloud: false,
    optimizerAnalysis: null,
    optimizerAnalysisLoading: false,
    optimizerAnalysisError: "",
    optimizerArtifacts: [],
    optimizerArtifactsLoading: false,
    optimizerArtifactsError: "",
    optimizerDetail: null,
    optimizerDetailLoading: false,
    optimizerDetailError: "",
    optimizerGenerating: false,
    optimizerMutating: false,
    optimizerNotice: "",
    optimizerNoticeError: false,
    optimizerDiffMode: "unified",
    optimizerRequestedArtifactId: null,

    benchCreateModeOptions: [
      { key: "python", label: "Python coding tests", note: "Ready-made, no key needed to create" },
      { key: "personal", label: "Match my usage", note: "General tasks, mixed like your own work" },
      { key: "description", label: "From a description", note: "Say what to test; Fireworks writes the tasks" },
      { key: "session", label: "From a past session", note: "Turn one agent session into a task" },
      { key: "import", label: "Import a file", note: "JSON or JSONL" },
    ],
    benchTab: "library",
    benchmarks: [],
    benchmarksLoading: false,
    benchmarksError: "",
    benchSelectedId: null,
    benchDetail: null,
    benchDetailLoading: false,
    benchDetailError: "",
    benchAllowLocalExec: initialLocalExec,
    execConfirmOpen: false,
    runMode: "models",
    runPick: "python",
    runPresets: {
      python: { title: "Quick Python tests", note: "5 small tasks, done in a minute or two", tasks: 5 },
      hard: { title: "Hard Python tests", note: "6 demanding tasks that separate models. Takes minutes", tasks: 6 },
    },
    execConfirmThen: "startTest",
    runShowAllSets: false,
    runPreparing: false,
    runPageReady: false,
    modelPickerOpen: false,
    exampleRun: null,
    benchAdvisor: null,
    benchAdvisorLoading: false,
    benchAdvisorError: "",
    advisorTasks: 50,
    advisorEvalMode: "patch",
    advisorObjective: "authoring",
    advisorSyncBusy: false,
    advisorSyncNotice: "",
    advisorSyncError: "",
    benchLibraryFilter: "all",
    benchAudits: [],
    benchAuditBusy: false,
    benchAuditNotice: "",
    benchAuditError: "",
    benchValidateBusy: false,
    benchValidateNotice: "",
    benchEditingTasks: false,
    benchTaskDrafts: {},
    benchSaveBusy: false,
    benchCreateMode: "python",
    benchCreateName: "",
    benchCreateDescription: "",
    benchCreateCount: 3,
    benchCreateDifficulty: "",
    benchCreateLanguage: "",
    benchCreateCategory: "",
    benchCreateSessionId: "",
    benchCreateSessionName: "",
    benchCreateSessionLanguage: "",
    benchCreateSessionOptions: [],
    benchCreateSessionsLoading: false,
    benchImportText: "",
    benchImportFormat: "auto",
    benchCreateBusy: false,
    benchCreateError: "",
    benchCreateNotice: "",
    arenaProviders: null,
    arenaProvidersLoading: false,
    arenaProvidersError: "",
    arenaAddedModels: [],
    arenaModelsPool: [],
    arenaSelectedModels: {},
    arenaCustomModel: "",
    arenaAttempts: 1,
    arenaConcurrency: 8,
    arenaMaxTokens: 24576,
    arenaSpendCap: 2,
    arenaExecutionMode: "patch",
    arenaMaxTurns: 8,
    arenaAllowDraftExperimental: false,
    arenaRuns: [],
    arenaRunsLoading: false,
    arenaRunsError: "",
    arenaActiveRunId: null,
    arenaDetail: null,
    arenaDetailLoading: false,
    arenaDetailError: "",
    arenaStartBusy: false,
    arenaStartError: "",
    arenaCancelBusy: false,
    arenaInspect: null,
    arenaRunBenchmark: null,
    abArtifacts: [],
    abArtifactId: null,
    abRuns: [],
    abActiveRunId: null,
    abDetail: null,
    abStartBusy: false,
    abStartError: "",

    leaderboardObjectiveOptions: [
      { key: "best_quality", label: "Highest quality" },
      { key: "best_value", label: "Best value" },
      { key: "lowest_latency", label: "Lowest latency" },
      { key: "open_weight_best", label: "Open-weight only" },
    ],
    leaderboardModeOptions: [
      { key: "matched", label: "Same tasks only" },
      { key: "exploratory", label: "All runs" },
    ],
    leaderboardBenchmarkId: "",
    leaderboardObjective: "best_quality",
    leaderboardMode: "matched",
    leaderboard: null,
    leaderboardLoading: false,
    leaderboardError: "",

    workloadSuiteTypeOptions: [
      { key: "daily_driver", label: "Daily Driver" },
      { key: "pain_points", label: "Pain Points" },
      { key: "expensive_work", label: "Expensive Work" },
      { key: "context_efficiency", label: "Context Efficiency" },
    ],
    workloadTaskCountOptions: [4, 8, 12, 16],
    workload: null,
    workloadLoading: false,
    workloadError: "",
    workloadRefining: false,
    workloadRefineError: "",
    workloadRefineNotice: "",
    activityMetrics: null,
    activityLoading: false,
    activityError: "",
    personalSuiteType: "daily_driver",
    personalTaskCount: 8,
    personalSeed: "",
    personalUseFireworksParams: false,
    personalBusy: false,
    personalError: "",
    personalNotice: "",

    envStatusOptions: [
      { key: "", label: "All statuses" },
      { key: "candidate", label: "Candidate" },
      { key: "draft", label: "Draft" },
      { key: "ready", label: "Ready" },
      { key: "verified", label: "Verified" },
      { key: "failed", label: "Failed" },
    ],
    environmentsProjectFilter: null,
    environmentsStatusFilter: "",
    environmentsInventory: null,
    environmentsLoading: false,
    environmentsError: "",
    environmentsDiscoverBusy: false,
    environmentsDiscoverNotice: "",
    environmentsDiscoverError: "",
    envBackends: null,
    envBackendsLoading: false,
    envBackendsError: "",
    envSelectedId: null,
    envDetail: null,
    envDetailLoading: false,
    envDetailError: "",
    envEditBaseCommit: "",
    envEditVerifyCmd: "",
    envSaveBusy: false,
    envNotice: "",
    envNoticeError: false,
    envPreflightBusy: false,
    envPreflightResult: null,
    envExportBusy: false,
    envExportJson: "",
    envSendBusy: false,
    envMineBusy: false,
    envMineError: "",
    envMineResult: null,
    envVerifyConfirm: false,
    envVerifyBusy: false,
    envVerifyError: "",
    envVerifyResult: null,
    envVerifications: [],
    envVerificationsLoading: false,
    envCompileBusy: false,
    envCompileError: "",
    envCompileResult: null,
    envCompileContextMode: "blind_repo_tree",

    scanning: false,
    newDataAvailable: false,
    reportsUpdating: 0,
    scanNotice: "",
    scanNoticeIsError: false,

    get shortcutLabel() {
      return /Mac|iPhone|iPad/.test(navigator.platform || "") ? "⌘K" : "Ctrl K";
    },

    async init() {
      this.theme = document.documentElement.dataset.theme === "dark" ? "dark" : "light";
      hashHandler = () => this.applyRoute();
      window.addEventListener("hashchange", hashHandler);
      this.setupChartObserver();
      nowTimer = setInterval(() => {
        this.nowTick = Date.now();
      }, 30000);
      this.watchChanges();
      await Promise.all([this.loadStatus(), this.loadProjects(), this.loadSemanticStatus(), this.loadOpenRouterSettings(), this.loadFireworksSettings(), this.loadPriceSettings(), this.loadDesktopApp()]);
      await this.applyRoute();
      await this.loadDoctorCount();
    },

    destroy() {
      isClosed = true;
      if (hashHandler) window.removeEventListener("hashchange", hashHandler);
      if (nowTimer) clearInterval(nowTimer);
      if (charts.observer) charts.observer.disconnect();
      if (charts.daily && !charts.daily.isDisposed()) charts.daily.dispose();
      if (charts.evolutionObserver) charts.evolutionObserver.disconnect();
      if (charts.evolution && !charts.evolution.isDisposed()) charts.evolution.dispose();
      if (searchDebounce) clearTimeout(searchDebounce);
      if (paletteDebounce) clearTimeout(paletteDebounce);
      if (semanticJobTimer) clearInterval(semanticJobTimer);
      if (arenaPollTimer) clearInterval(arenaPollTimer);
      if (abPollTimer) clearInterval(abPollTimer);
      if (backgroundScanTimer) clearInterval(backgroundScanTimer);
      if (handoffCopiedTimer) clearTimeout(handoffCopiedTimer);
      if (toastTimer) clearTimeout(toastTimer);
    },

    setToast(message, isError = false) {
      if (toastTimer) {
        clearTimeout(toastTimer);
        toastTimer = null;
      }
      this.scanNotice = String(message || "");
      this.scanNoticeIsError = Boolean(isError);
      if (this.scanNotice && !this.scanNoticeIsError) {
        toastTimer = setTimeout(() => {
          this.scanNotice = "";
          this.scanNoticeIsError = false;
          toastTimer = null;
        }, 6000);
      }
    },

    dismissToast() {
      if (toastTimer) {
        clearTimeout(toastTimer);
        toastTimer = null;
      }
      this.scanNotice = "";
      this.scanNoticeIsError = false;
    },

    headingText(value) {
      return decodeHeadingText(value);
    },

    projectMonogram(name) {
      const words = String(name || "")
        .trim()
        .split(/[\s_\-./]+/)
        .filter(Boolean);
      if (words.length === 0) return "PX";
      if (words.length === 1) return words[0].slice(0, 2).toUpperCase();
      return (words[0][0] + words[1][0]).toUpperCase();
    },

    searchSnippetHtml(snippet) {
      const raw = String(snippet || "");
      let html = escapeHtml(raw);
      if (/\[match\]/.test(raw)) {
        return html
          .replace(/\[match\]/g, '<mark class="search-match">')
          .replace(/\[\/match\]/g, "</mark>");
      }
      return html.replace(/\[([^\[\]]+)\]/g, '<mark class="search-match">$1</mark>');
    },

    fireworksModelReady() {
      const m = String(this.semanticStatus?.model || "").trim();
      return Boolean(this.semanticStatus?.fireworks_configured && m && m !== "unconfigured");
    },

    onGlobalKeydown(event) {
      if ((event.ctrlKey || event.metaKey) && !event.altKey && event.key.toLowerCase() === "k") {
        event.preventDefault();
        this.openPalette();
        return;
      }
      if (event.key === "Escape") {
        if (this.searchPaletteOpen) {
          event.preventDefault();
          this.closePalette();
        } else if (this.homeDetailKey) {
          event.preventDefault();
          this.closeHomeDetail();
        } else if (this.envSelectedId) {
          event.preventDefault();
          this.closeEnvironmentDrawer();
        } else if (this.arenaInspect) {
          event.preventDefault();
          this.arenaInspect = null;
        } else if (this.sidebarMobileOpen) {
          event.preventDefault();
          this.closeMobileSidebar();
        }
      }
    },

    toggleSidebar() {
      this.sidebarCollapsed = !this.sidebarCollapsed;
      try {
        localStorage.setItem("palinex-sidebar", this.sidebarCollapsed ? "collapsed" : "expanded");
      } catch {}
      this.$nextTick(() => {
        if (charts.daily && !charts.daily.isDisposed()) charts.daily.resize();
        if (charts.evolution && !charts.evolution.isDisposed()) charts.evolution.resize();
      });
    },

    closeMobileSidebar() {
      this.sidebarMobileOpen = false;
    },

    setTheme(next) {
      if (next !== "light" && next !== "dark") return;
      this.theme = next;
      document.documentElement.dataset.theme = next;
      try {
        localStorage.setItem("palinex-theme", next);
      } catch {}
      this.$nextTick(() => {
        this.renderCharts();
        this.renderEvolutionChart();
        if (this.trendsShown) this.loadTrends();
      });
    },

    // ---- Navigation: one question per page ----

    navSection() {
      if (this.view === "experiments") return "compare";
      if (this.view === "activity") {
        if (this.activityTab === "sessions") return "work";
        return this.activityTab === "insights" ? "doctor" : "trends";
      }
      if (this.view === "projects") return "work";
      return this.view;
    },

    compareTab() {
      if (this.experimentsTab === "leaderboard") return "results";
      if (this.experimentsTab === "environments") return "replay";
      if (this.experimentsTab === "benchmarks") return this.benchTab === "results" ? "results" : "sets";
      return "run";
    },

    pageTitle() {
      const titles = {
        home: "Home",
        work: "Work",
        compare: "Compare models",
        doctor: "Doctor",
        trends: "Trends",
        settings: "Settings",
      };
      return titles[this.navSection()] || "Palinex";
    },

    pageQuestion() {
      const questions = {
        home: "Your coding agents at a glance",
        work: this.selectedSessionId ? "" : "What did I work on, and how do I hand it over?",
        compare: "Which model is best for my work?",
        doctor: "What keeps going wrong, and how do I fix it?",
        trends: "How is my usage changing?",
        settings: "Agents, keys and data",
      };
      return questions[this.navSection()] || "";
    },

    // ---- Home: first run and next steps ----

    isFirstRun() {
      if (!this.status || !this.overview || !this.projectsLoaded) return false;
      if (this.projects.length || Number(this.overview.total_sessions) > 0) return false;
      return !(this.status.sources || []).some((s) => Number(s.sessions) > 0);
    },

    firstScanRunning() {
      return this.runBlockedByScan() && Boolean(this.status?.background_scan?.first_scan);
    },

    // Numbers from half of a first scan look final, so Home waits for the end.
    showFirstRun() {
      return this.firstScanRunning() || this.isFirstRun();
    },

    scanError() {
      return this.runBlockedByScan() ? "" : this.status?.background_scan?.last_error || "";
    },

    firstRunTitle() {
      if (this.runBlockedByScan()) return "Reading your agent history…";
      if (this.scanError()) return "Palinex could not read your agent history";
      return (this.status?.sources || []).some((s) => s.detected) ? "No sessions read yet" : "No agent history found yet";
    },

    firstRunText() {
      if (this.runBlockedByScan()) {
        const read = (this.status?.sources || []).reduce((sum, s) => sum + Number(s.sessions || 0), 0);
        return pluralize(read, "session") + " read so far. A long history can take several minutes. Your usage appears here when the scan is done.";
      }
      if (this.scanError()) return this.scanError();
      return "Palinex reads the logs that coding agents already keep on this computer. If you just installed an agent, use it once, then scan again.";
    },

    firstRunState(src) {
      if (!src.enabled) return "off";
      if (!src.detected) return "not found";
      if (src.last_scanned_at) return pluralize(src.sessions, "session");
      if (!this.runBlockedByScan()) return "found";
      return Number(src.sessions) > 0 ? "reading, " + pluralize(src.sessions, "session") : "waiting";
    },

    setGuide(on) {
      this.guideOn = Boolean(on);
      try {
        localStorage.setItem("palinex-guide", on ? "shown" : "hidden");
      } catch {}
      if (!on) this.setToast("Guide hidden. You can show it again in Settings.");
    },

    // Only for agents that are on this computer.
    agentCommands() {
      const found = new Set((this.status?.sources || []).filter((s) => s.detected && s.enabled).map((s) => s.name));
      return (this.status?.agent_commands || []).filter((item) => found.has(item.source));
    },

    async copyAgentCommand(item) {
      const ok = await this.copyText(item.command);
      if (ok) this.setToast(`Copied. Run it in your project folder, then restart ${item.agent}.`);
      else this.setToast("Could not copy. Select the command and copy it.", true);
    },

    setNextCards(on) {
      this.nextCardsOn = Boolean(on);
      try {
        localStorage.setItem("palinex-next-cards", on ? "shown" : "hidden");
      } catch {}
      if (!on) this.setToast("Hidden. You can show it again in Settings.");
    },

    // Some agents record their own notifications as the last request.
    lastObjective(intel = this.homeIntel) {
      const text = this.headingText(intel?.last_objective || "").trim();
      return /^([<{[]|Base directory for this skill)/.test(text) ? "" : text;
    },

    firstOf(list, name, count) {
      const all = list || [];
      return this.openLists[name] ? all : all.slice(0, count);
    },

    // The part of a command that says what it does. The tooltip has all of it.
    shortCommand(command) {
      const text = String(command || "").replace(/\s+/g, " ").trim();
      if (!text) return "—";
      const setup = /^(cd|call|set|export|echo|git|source)\s|vcvars|^\$?\w+=/i;
      const parts = text
        .split(/\s*(?:&&|;)\s*/)
        .map((part) => part.replace(/\s*(?:2>&1)?\s*\|.*$/, "").replace(/\s*2>&1.*$/, "").replace(/^[\s'"`(]+|[\s'"`)]+$/g, ""))
        .filter((part) => part && !setup.test(part));
      return parts.find((part) => /\b(test|pytest|check|build|lint|clippy)\b/i.test(part)) || parts[0] || text;
    },

    attributionRows() {
      const cells = this.harnessAttribution?.cells || [];
      return cells.slice().sort((a, b) => b.sessions - a.sessions);
    },

    environmentTitle(env) {
      const spec = this.safeJsonParse(env?.spec_json) || {};
      return this.lastObjective({ last_objective: spec.session_title || spec.objective }) || this.headingText(env?.name || "");
    },

    environmentStatus(env) {
      const labels = { candidate: "Not checked yet", draft: "Not checked yet", ready: "Ready to check", verified: "Checked", failed: "Check failed" };
      return labels[env?.status] || env?.status || "—";
    },

    // Ranking counts only complete answers, so a model that is cut off often
    // can still lead. Say how many answers are missing.
    leaderboardPickWarning() {
      const row = (this.leaderboard?.models || []).find((m) => m.model === this.leaderboardDailyDriver()?.model);
      if (!row?.errors) return "";
      return row.errors + " of its " + pluralize(row.errors + row.attempts, "answer") + " were missing or cut off. They do not count in the pass rate here.";
    },

    // ---- Doctor: one list of problems ----

    plainText(text) {
      return String(text || "")
        .replace(/`/g, "")
        .replace(/(\d+) ([a-z]+)\((?:s|es)\)/gi, (_, n, word) => pluralize(Number(n), word, /(?:s|x|ch|sh)$/i.test(word) ? word + "es" : word + "s"))
        .replace(/([a-z]+)\(s\)/gi, "$1s")
        .replace(/>=\s*(\d+)/g, "at least $1")
        .replace(/project #(\d+)/gi, (match, id) => this.projects.find((p) => String(p.id) === id)?.name || match);
    },

    doctorCategory(category) {
      const c = String(category || "");
      if (c.startsWith("repeated_context_read")) return "reads";
      if (c.startsWith("verification_friction")) return "checks";
      if (c.startsWith("recurring_setup_failure")) return "setup";
      if (c === "output_budget" || c === "output_truncation") return "output";
      return c;
    },

    // Findings about one file or command come first. A general finding of the
    // same kind is added to the first of them, so nothing is listed twice.
    doctorItems(recs = this.homeRemediation, diags = this.diagnosticsReport?.diagnostics) {
      const kinds = {
        reads: "Files read again and again",
        checks: "Failing checks",
        setup: "Broken setup steps",
        output: "Answers cut off",
      };
      const actions = {
        reads: { label: "Create a file map", artifact: "repo_map" },
        checks: { label: "Draft AGENTS.md", artifact: "agents_md" },
        setup: { label: "Draft AGENTS.md", artifact: "agents_md" },
        output: { label: "Compare models", compare: true },
      };
      const opens = (refs) => (refs || []).filter((ref) => this.canOpenEvidence(ref));
      const items = (recs || []).map((rec) => {
        const category = this.doctorCategory(rec.category);
        const m = rec.baseline_metric || {};
        let title = this.plainText(rec.problem_description);
        let what = this.plainText(rec.observed_impact);
        let fix = this.plainText(rec.proposed_intervention);
        let check = this.plainText(rec.verification_method);
        if (category === "reads" && m.path && m.read_count) {
          title = String(m.path).split(/[\\/]/).pop() + " was read " + this.fmtNum(m.read_count) + " times";
          what = "Agents opened " + m.path + " in " + pluralize(m.session_count, "session") + ". Every read costs tokens again.";
          fix = "Describe this file in a short map of the project, or start new sessions from a handoff. Update the text when the file changes.";
          check = "Work as usual for some sessions, then look here again. The number of reads per session should go down.";
        } else if (category === "checks" && m.command) {
          const total = Number(m.failure_count || 0) + Number(m.success_count || 0);
          title = m.command + " failed " + this.fmtNum(m.failure_count) + " of " + pluralize(total, "time");
          what = "Agents run this command to check their work. When it fails for a reason outside the task, they lose time on it.";
          fix = "Run " + m.command + " yourself and repair what stops it. Then write the exact command, and what it needs, into AGENTS.md.";
          check = "Run " + m.command + " again. Then see if the failures stop in new sessions.";
        } else if (category === "setup" && m.failure_signature) {
          title = "\"" + m.failure_signature + "\" came back " + pluralize(m.occurrence_count, "time");
          what = "Agents hit the same error in " + pluralize((m.supporting_sessions || []).length, "session") + ". Each time they had to find a way around it.";
          // The next command that worked is often unrelated. Offer it only
          // when it helped more than once and can be read at a glance.
          const recipe = m.recovery_recipe || {};
          const command = String(recipe.command || "");
          fix = Number(recipe.successful_observations) > 1 && command && command.length <= 100
            ? "This command worked after the error in more than one session: " + command + ". Check that it fits, then write it into AGENTS.md."
            : "Open a session to see the cause. Then write the setup step that works into AGENTS.md.";
          check = "Work as usual for some sessions, then look here again.";
        }
        // Old or small problems stay in the list, but do not ask for action.
        const count = Number(m.read_count || m.failure_count || m.occurrence_count || 0);
        const seen = Date.parse(m.latest_observation_at || "");
        const recent = Number.isNaN(seen) || Date.now() - seen < 30 * 86400000;
        const large = category !== "reads" || Number(m.repeated_read_sessions) >= 5;
        return {
          key: "rec-" + rec.recommendation_id,
          rec,
          category,
          level: ["actionable", "regressed"].includes(rec.state) && recent && large ? "fix" : "watch",
          count,
          kind: kinds[category] || category.replace(/_/g, " "),
          projectId: rec.project_id || null,
          project: this.projects.find((p) => p.id === rec.project_id)?.name || "",
          title,
          what,
          fix,
          check,
          more: this.plainText(rec.observed_impact),
          refs: opens(rec.evidence_refs),
          action: actions[category] || null,
        };
      });
      for (const diag of diags || []) {
        const category = this.doctorCategory(diag.category);
        const same = items.find((item) => item.category === category);
        if (same) {
          same.more += " Overall: " + this.plainText(diag.summary);
          continue;
        }
        items.push({
          key: "diag-" + this.diagnosticKey(diag),
          rec: null,
          category,
          level: ["critical", "high", "error"].includes(String(diag.severity).toLowerCase()) ? "fix" : "watch",
          count: 0,
          kind: kinds[category] || category.replace(/_/g, " "),
          projectId: null,
          project: "",
          title: this.plainText(diag.title),
          what: this.plainText(diag.summary),
          fix: this.plainText(diag.recommendation),
          check: "",
          more: "",
          refs: opens(diag.evidence_refs),
          action: actions[category] || null,
        });
      }
      return items.sort((a, b) => Number(b.level === "fix") - Number(a.level === "fix") || b.count - a.count);
    },

    visibleDoctorItems() {
      const items = this.doctorItems();
      return this.doctorShowAll ? items : items.slice(0, 8);
    },

    doctorLoading() {
      return this.homeRemediationLoading || this.diagnosticsLoading;
    },

    doctorSummary() {
      const items = this.doctorItems();
      const fixes = items.filter((i) => i.level === "fix").length;
      const rest = items.length - fixes;
      return pluralize(fixes, "problem") + " to fix" + (rest ? " · " + rest + " to keep an eye on" : "");
    },

    doctorHeadline() {
      if (this.doctorCount === null) return "Checking your history…";
      return this.doctorCount > 0 ? pluralize(this.doctorCount, "problem") + " to fix" : "Nothing urgent";
    },

    setDoctorCount(items) {
      const fixes = items.filter((i) => i.level === "fix");
      this.doctorCount = fixes.length;
      this.doctorTop = (fixes[0] || items[0])?.title || "";
    },

    async loadDoctor(projectId = this.diagnosticsProjectId) {
      await Promise.all([this.loadHomeRemediation(projectId), this.loadDiagnostics(projectId)]);
      if (!this.diagnosticsProjectId && !this.diagnosticsError) this.setDoctorCount(this.doctorItems());
    },

    // For the menu and Home. It does not touch what the Doctor page shows.
    // A new report takes much memory. So only the Doctor page makes one, and
    // Home when there is none yet.
    async loadDoctorCount() {
      if (this.view === "doctor" || !this.projects.length) return;
      try {
        const last = async (url) =>
          (await fetchJson(url + (url.includes("?") ? "&" : "?") + "last=1")) ?? (this.view === "home" ? fetchJson(url) : null);
        const [recs, report] = await Promise.all([last("/api/remediation?limit=100"), last("/api/diagnostics")]);
        this.setDoctorCount(this.doctorItems(recs?.recommendations || [], report?.diagnostics || []));
      } catch {
        this.doctorCount = 0;
      }
    },

    runDoctorAction(item) {
      if (!item?.action) return;
      if (item.action.compare) {
        this.setExperimentsTab("runs");
        return;
      }
      const projectId = item.projectId || Number(this.diagnosticsProjectId) || this.homeProject()?.id;
      this.openOptimizerForProject(projectId, item.action.artifact);
    },

    // ---- Fireworks key ----

    fireworksStatusLabel() {
      const s = this.fireworksSettings;
      if (!s) return "…";
      if (!s.configured) return "No key";
      return s.source === "env" ? "Key from environment" : "Key saved";
    },

    applyFireworksSettings(data) {
      this.fireworksSettings = data || {};
      this.fireworksModel = data?.configured ? data.model || "" : "";
    },

    async loadDesktopApp() {
      try {
        this.desktopApp = await fetchJson("/api/app");
      } catch {
        this.desktopApp = null;
      }
    },

    async saveStartAtSignIn(on) {
      this.desktopBusy = true;
      try {
        this.desktopApp = await fetchJson("/api/app", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ start_at_sign_in: on }),
        });
      } catch (err) {
        this.setToast("Windows did not save the change: " + err.message, true);
      } finally {
        this.desktopBusy = false;
      }
    },

    async loadPriceSettings() {
      try {
        this.priceSettings = await fetchJson("/api/settings/prices");
      } catch {
        this.priceSettings = null;
      }
    },

    async savePriceSettings(change) {
      this.priceBusy = true;
      this.priceError = "";
      try {
        this.priceSettings = await fetchJson("/api/settings/prices", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(change),
        });
        if (change.update) this.loadOverview();
      } catch (err) {
        this.priceError = err.message;
      } finally {
        this.priceBusy = false;
      }
    },

    async loadFireworksSettings() {
      try {
        this.applyFireworksSettings(await fetchJson("/api/settings/fireworks"));
      } catch (err) {
        this.fireworksError = "Could not load the Fireworks settings: " + err.message;
      }
    },

    async postFireworks(path, body) {
      return fetchJson("/api/settings/fireworks" + path, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body),
      });
    },

    // Check first, so that a wrong key is never saved.
    async saveFireworksSettings() {
      if (this.fireworksBusy) return;
      this.fireworksBusy = true;
      this.fireworksError = "";
      this.fireworksNotice = "";
      try {
        const key = this.fireworksApiKey.trim();
        const test = await this.postFireworks("/test", key ? { api_key: key } : {});
        if (!test.ok) {
          this.fireworksError = test.error || "Fireworks did not accept this key.";
          return;
        }
        const body = { model: this.fireworksModel.trim() };
        if (key) body.api_key = key;
        this.applyFireworksSettings(await this.postFireworks("", body));
        this.fireworksApiKey = "";
        this.fireworksNotice = "Connected. " + pluralize(test.models, "model") + " available.";
        await this.refreshProviders();
      } catch (err) {
        this.fireworksError = "Could not save the key: " + err.message;
      } finally {
        this.fireworksBusy = false;
      }
    },

    async clearFireworksKey() {
      if (this.fireworksBusy) return;
      this.fireworksBusy = true;
      this.fireworksError = "";
      this.fireworksNotice = "";
      try {
        this.applyFireworksSettings(await this.postFireworks("", { clear_api_key: true, model: "" }));
        this.fireworksNotice = "The saved key was removed.";
        await this.refreshProviders();
      } catch (err) {
        this.fireworksError = "Could not remove the key: " + err.message;
      } finally {
        this.fireworksBusy = false;
      }
    },

    async refreshProviders() {
      this.arenaProviders = null;
      await Promise.all([this.loadStatus(), this.loadSemanticStatus()]);
      await this.loadArenaModelsPool();
    },

    // ---- Run a test ----

    originLabel(origin) {
      const labels = {
        python_exec: "Python tests",
        synthetic: "General tasks",
        derived: "Based on your history",
        reconstructed: "From a commit",
        imported: "Imported",
      };
      return labels[origin] || String(origin || "").replace(/_/g, " ");
    },

    presetTaskSet(key) {
      const match = key === "hard" ? (b) => b.name === "Hard Python tests" : (b) => b.origin === "python_exec";
      return (this.benchmarks || []).find(match) || null;
    },

    allRunTaskCards() {
      const presets = Object.entries(this.runPresets);
      const made = presets.map(([key]) => this.presetTaskSet(key)?.id);
      const cards = presets.map(([key, p]) => ({ key, title: p.title, note: p.note }));
      for (const b of this.benchmarks || []) {
        if (made.includes(b.id)) continue;
        cards.push({ key: b.id, title: this.headingText(b.name), note: pluralize(b.task_count, "task") + " · " + this.originLabel(b.origin) });
      }
      return cards;
    },

    runTaskCards() {
      const cards = this.allRunTaskCards();
      if (this.runShowAllSets) return cards;
      return cards.filter((card, i) => i < 3 || card.key === this.runPick);
    },

    runHiddenTaskSets() {
      return this.allRunTaskCards().length - this.runTaskCards().length;
    },

    pickRunTasks(key) {
      this.runPick = key;
      this.arenaStartError = "";
      const id = key in this.runPresets ? this.presetTaskSet(key)?.id : key;
      this.benchDetail = null;
      this.benchSelectedId = id || null;
      if (id) this.loadBenchmarkDetail(id);
    },

    // The page opens with tasks chosen: those in the link, or a ready-made set.
    syncRunPick() {
      const id = Number(this.benchSelectedId) || null;
      const preset = Object.keys(this.runPresets).find((key) => id && this.presetTaskSet(key)?.id === id);
      const known = id && this.benchmarks.some((b) => b.id === id);
      this.runPick = preset || (known ? id : this.runPick in this.runPresets ? this.runPick : "python");
      this.benchSelectedId = known ? id : this.presetTaskSet(this.runPick)?.id || null;
    },

    needsLocalExec() {
      if (this.runPick in this.runPresets || this.usesHarness()) return true;
      if (this.benchDetail) return this.benchmarkHasExecutableTasks();
      return Boolean((this.benchmarks || []).find((b) => b.id === this.runPick)?.has_executable_tasks);
    },

    setAllowLocalExec(on) {
      this.benchAllowLocalExec = Boolean(on);
      try {
        localStorage.setItem("palinex-allow-local-exec", on ? "yes" : "no");
      } catch {}
    },

    // "claude-code:claude-opus-5-5" is a model inside a coding agent.
    harnessOf(model) {
      const id = /^(claude-code|codex|antigravity|opencode|vibe|gemini-cli):/.exec(String(model || ""))?.[1];
      return id ? { id, name: HARNESS_NAMES[id] } : null;
    },

    usesHarness() {
      return this.selectedArenaModels().some((m) => this.harnessOf(m));
    },

    bareModel(model) {
      const text = String(model || "");
      return (this.harnessOf(text) ? text.slice(text.indexOf(":") + 1) : text).split("/").pop();
    },

    shortModel(model) {
      const harness = this.harnessOf(model);
      if (!harness) return this.bareModel(model);
      const name = this.bareModel(model);
      return harness.name + " " + (harness.id === "claude-code" ? name.replace(/^claude-/, "") : name);
    },

    async loadHarnesses() {
      if (this.harnessesLoading || this.harnessesLoaded) return;
      this.harnessesLoading = true;
      try {
        // Most agents are there at once. Some need seconds to list their models.
        this.harnesses = await fetchJson("/api/arena/harnesses?quick=true");
        this.selectFirstAgents();
        await this.loadArenaModelsPool();
        this.harnesses = await fetchJson("/api/arena/harnesses");
        this.harnessesLoaded = true;
      } catch {
        this.harnesses = this.harnesses || [];
      } finally {
        this.harnessesLoading = false;
      }
      this.selectFirstAgents();
      await this.loadArenaModelsPool();
    },

    selectFirstAgents() {
      // Start with the model you use most in each agent, at most three.
      const order = ["claude-code", "antigravity", "opencode", "codex", "vibe", "gemini-cli"];
      const first = order
        .map((id) => this.harnesses.find((h) => h.id === id)?.models[0]?.id)
        .filter(Boolean)
        .slice(0, 3);
      if (first.length && !this.modelsTouched) {
        const selected = {};
        for (const id of first) selected[id] = true;
        if (first.length === 1) for (const id of this.harnesses[0].models.slice(1, 3)) selected[id.id] = true;
        this.arenaSelectedModels = selected;
      }
    },

    modelHint(model) {
      const sessions = this.harnesses.flatMap((h) => h.models).find((m) => m.id === model)?.sessions;
      if (sessions) return pluralize(sessions, "session") + " in 90 days";
      return this.harnessOf(model) ? "" : this.arenaModelLabel(model);
    },

    // Agents first: that is how models are used. Plain API models come after.
    modelGroups() {
      const query = this.arenaCustomModel.trim();
      const pool = this.filteredModelPool();
      const groups = this.harnesses.map((h) => ({ id: h.id, name: h.name, hint: "", all: pool.filter((m) => this.harnessOf(m)?.id === h.id) }));
      groups.push({ id: "api", name: "Models without an agent", hint: "One answer from the API, no tools", all: pool.filter((m) => !this.harnessOf(m)) });
      return groups
        .filter((g) => g.all.length)
        .map((g) => {
          const models = query ? g.all.slice(0, 40) : g.all.filter((m, i) => i < 5 || this.arenaSelectedModels[m]);
          return { ...g, models, more: g.all.length - models.length };
        });
    },

    filteredModelPool() {
      const query = this.arenaCustomModel.trim().toLowerCase();
      return this.arenaModelsPool.filter(
        (m) => !query || m.toLowerCase().includes(query) || this.arenaModelLabel(m).toLowerCase().includes(query)
      );
    },

    toggleModelPicker() {
      this.modelPickerOpen = !this.modelPickerOpen;
      this.arenaCustomModel = "";
      if (this.modelPickerOpen) this.$nextTick(() => document.getElementById("model-picker-search")?.focus());
    },

    arenaIsRunning() {
      return ["queued", "running"].includes(this.arenaDetail?.run?.status);
    },

    runBusy() {
      const abRunning = this.runMode === "context" && ["queued", "running"].includes(this.abDetail?.status);
      return this.runPreparing || this.arenaStartBusy || this.abStartBusy || this.arenaIsRunning() || abRunning;
    },

    runButtonLabel() {
      if (this.runPreparing) return "Preparing tasks…";
      if (this.arenaStartBusy || this.abStartBusy) return "Starting…";
      return this.runBusy() ? "Running…" : "Run test";
    },

    // A scan writes to the same database, and a test would fail while it waits.
    runBlockedByScan() {
      return this.scanning || this.backgroundScanning();
    },

    runSummary() {
      if (!this.arenaProviders) return "";
      if (this.runBlockedByScan()) return "Palinex is reading your history. You can run a test when it is done.";
      if (this.harnessesLoading && !this.arenaAnyProviderConfigured()) return "Looking for coding agents…";
      if (!this.arenaAnyProviderConfigured()) return "Choose an agent or connect a provider in step 2 first.";
      const models = this.selectedArenaModels().length;
      if (!models) return "Choose at least one agent or model.";
      const tasks = this.runPresets[this.runPick]?.tasks || Number(this.benchmarks.find((b) => b.id === this.runPick)?.task_count || 0);
      const attempts = Math.max(1, Number(this.arenaAttempts) || 1);
      const requests = tasks * models * attempts * (this.runMode === "context" ? 2 : 1);
      const limit = Number(this.arenaSpendCap) > 0 ? "stops at " + this.fmtUsd(this.arenaSpendCap) : "no cost limit";
      return pluralize(requests, "request") + " · " + limit;
    },

    // Make a ready-made set on first use, and make sure its tasks can run.
    async ensureTaskSet() {
      const preset = this.runPick;
      if (!(preset in this.runPresets)) return;
      let id = this.presetTaskSet(preset)?.id;
      if (!id) {
        const hard = preset === "hard";
        const body = hard
          ? { content: await (await fetch("/hard-python-tests.json")).text(), format: "json" }
          : { verify_now: true, name: "Python coding tests" };
        const made = await fetchJson(hard ? "/api/benchmarks/import" : "/api/benchmarks/generate-python-exec", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(body),
        });
        id = (made?.benchmark?.benchmark || made?.benchmark)?.id;
        await this.loadBenchmarks();
      }
      await this.loadBenchmarkDetail(id);
      const ready = () => (this.benchDetail?.tasks || []).some((t) => t.validation_status === "validated");
      if (!ready()) await this.validateBenchmark();
      if (!ready()) throw new Error("These tests cannot run here. Install Python 3, or choose other tasks.");
    },

    async startTest() {
      if (this.runBusy() || this.runBlockedByScan()) return;
      this.arenaStartError = "";
      this.abStartError = "";
      if (this.needsLocalExec() && !this.benchAllowLocalExec) {
        this.execConfirmThen = "startTest";
        this.execConfirmOpen = true;
        return;
      }
      this.modelPickerOpen = false;
      this.runPreparing = true;
      try {
        await this.ensureTaskSet();
      } catch (err) {
        this.arenaStartError = err.message;
        return;
      } finally {
        this.runPreparing = false;
      }
      if (this.runMode === "context") {
        await this.startContextAbRun();
        return;
      }
      await this.startArenaRun();
      if (this.arenaStartError) return;
      if (history.replaceState) history.replaceState(null, "", "#/experiments?tab=runs&arena_run=" + this.arenaActiveRunId);
      this.showRunResult();
    },

    // Bring the result to the top, so that the whole table is in view.
    showRunResult() {
      this.$nextTick(() => document.getElementById("run-result")?.scrollIntoView({ behavior: "smooth", block: "start" }));
    },

    // ---- Watch a run live ----

    raceVisible() {
      return this.arenaIsRunning() && this.shownRun() === this.arenaDetail;
    },

    // One lane per model, one square per answer.
    raceLanes(detail = this.shownRun()) {
      if (!detail) return [];
      const tasks = detail.tasks || [];
      const attempts = Math.max(1, Number(detail.run?.attempts_per_task) || 1);
      // Requests start in a fixed order, so the first open ones are running.
      const active = new Set();
      if (["queued", "running"].includes(detail.run?.status)) {
        const done = new Set((detail.results || []).map((r) => [r.task_id, r.model, r.attempt].join()));
        for (const task of tasks) {
          for (const model of detail.run?.models || []) {
            for (let n = 1; n <= attempts; n++) {
              const id = [task.id, model, n].join();
              if (!done.has(id) && active.size < Number(detail.run?.concurrency || 1)) active.add(id);
            }
          }
        }
      }
      return (detail.run?.models || []).map((model) => {
        const rows = (detail.results || []).filter((r) => r.model === model);
        const lane = { model, cells: [], passed: 0, done: 0, cost: 0, finished: false };
        for (const task of tasks) {
          for (let attempt = 1; attempt <= attempts; attempt++) {
            const row = rows.find((r) => r.task_id === task.id && r.attempt === attempt);
            let state = "pending";
            if (row) {
              state = row.status === "passed" ? "passed" : "failed";
              lane.done += 1;
              lane.passed += state === "passed" ? 1 : 0;
              lane.cost += Number(row.cost_usd || 0);
            } else if (active.has([task.id, model, attempt].join())) {
              state = "running";
            }
            lane.cells.push({ key: task.id + "-" + attempt, state, title: task.title });
          }
        }
        lane.finished = lane.done === lane.cells.length;
        return lane;
      });
    },

    // Cost against quality. Neutral dots, and one color for the winner.
    renderValueChart(el) {
      const detail = this.shownRun();
      const pick = this.runVerdict(detail).pick;
      const rows = this.arenaModelSummary(detail).filter((m) => m.runs > 0 && m.cost > 0);
      const theme = this.theme;
      if (!el || typeof echarts === "undefined" || rows.length < 3) return;
      this.$nextTick(() => {
        if (!el.isConnected || !el.offsetParent) return;
        const chart = echarts.getInstanceByDom(el) || echarts.init(el, null, { renderer: "canvas" });
        if (!el.palinexResize) {
          el.palinexResize = new ResizeObserver(() => chart.resize());
          el.palinexResize.observe(el);
        }
        const text = cssVar("--text") || (theme === "dark" ? "#f5f5f5" : "#171717");
        const muted = cssVar("--text-muted");
        const low = Math.min(...rows.map((m) => (100 * m.passed) / m.runs));
        // Give each name the first side where it covers no dot and no other name.
        const costs = rows.map((m) => Math.log(m.cost));
        const left = Math.min(...costs) - Math.log(2);
        const wide = Math.max(...costs) + Math.log(2.5) - left;
        const bottom = Math.max(0, Math.floor((low - 12) / 20) * 20);
        const dots = rows.map((m) => ({
          ...m,
          x: ((Math.log(m.cost) - left) / wide) * (el.clientWidth - 72),
          y: ((112 - (100 * m.passed) / m.runs) / (112 - bottom)) * (el.clientHeight - 58),
        }));
        const taken = dots.map((m) => [m.x - 9, m.y - 9, m.x + 9, m.y + 9]);
        for (const m of dots) {
          const half = this.shortModel(m.model).length * 3.4;
          const boxes = {
            top: [m.x - half, m.y - 27, m.x + half, m.y - 10],
            bottom: [m.x - half, m.y + 10, m.x + half, m.y + 27],
            lower: [m.x - half, m.y + 27, m.x + half, m.y + 44],
            right: [m.x + 10, m.y - 8, m.x + 12 + 2 * half, m.y + 8],
            left: [m.x - 12 - 2 * half, m.y - 8, m.x - 10, m.y + 8],
          };
          const hits = (b) => taken.some((t) => b[0] < t[2] && t[0] < b[2] && b[1] < t[3] && t[1] < b[3]);
          m.side = Object.keys(boxes).find((side) => !hits(boxes[side])) || "top";
          taken.push(boxes[m.side]);
        }
        const axis = {
          axisLabel: { color: muted, fontSize: 11 },
          nameTextStyle: { color: muted, fontSize: 11 },
          axisLine: { show: false },
          axisTick: { show: false },
          splitLine: { lineStyle: { color: cssVar("--chart-grid") } },
        };
        chart.setOption(
          {
            animation: false,
            grid: { left: 44, right: 28, top: 18, bottom: 40 },
            xAxis: {
              ...axis,
              type: "log",
              name: "Cost of the whole test (log scale)",
              nameLocation: "middle",
              nameGap: 26,
              min: (v) => v.min / 2,
              max: (v) => v.max * 2.5,
              axisLabel: { ...axis.axisLabel, showMinLabel: false, showMaxLabel: false, formatter: (v) => "$" + v },
            },
            yAxis: {
              ...axis,
              type: "value",
              min: bottom,
              max: 112,
              interval: 20,
              axisLabel: { ...axis.axisLabel, formatter: (v) => (v > 100 ? "" : v + "%") },
            },
            tooltip: {
              trigger: "item",
              backgroundColor: cssVar("--surface-raised"),
              borderColor: cssVar("--border-strong"),
              textStyle: { color: text, fontSize: 12 },
              formatter: (p) => escapeHtml(p.data.name) + "<br>" + escapeHtml(p.data.note),
            },
            series: [
              {
                type: "scatter",
                symbolSize: 13,
                data: dots.map((m) => ({
                  name: this.shortModel(m.model),
                  note: m.passed + " of " + m.runs + " passed · " + this.fmtSmallUsd(m.cost) + " · " + (m.seconds === null ? "—" : m.seconds.toFixed(1) + " s"),
                  value: [m.cost, (100 * m.passed) / m.runs],
                  itemStyle: { color: m.model === pick ? cssVar("--success") : muted, borderColor: cssVar("--background"), borderWidth: 2 },
                  label: { position: m.side === "lower" ? "bottom" : m.side, distance: m.side === "lower" ? 23 : 6, color: m.model === pick ? text : muted, fontWeight: m.model === pick ? 600 : 400, textBorderColor: "transparent", textBorderWidth: 0 },
                })),
                label: { show: true, formatter: "{b}", fontSize: 11.5, distance: 6, textBorderWidth: 0 },
                emphasis: { scale: 1.4 },
              },
            ],
          },
          true
        );
      });
    },

    async loadExampleRun() {
      if (this.exampleRun) return;
      try {
        this.exampleRun = await fetchJson("/example-run.json");
      } catch {
        this.exampleRun = null;
      }
    },

    // The newest run that compares something, or else the newest with answers.
    latestRunToShow() {
      const done = this.arenaFinishedRuns().filter((r) => Number(r.completed_requests) > 0);
      return done.find((r) => (r.models || []).length > 1) || done[0] || null;
    },

    shownRun() {
      if (this.arenaDetail) return this.arenaDetail;
      return this.experimentsTab === "runs" && this.runPageReady ? this.exampleRun : null;
    },

    shownRunTitle() {
      const detail = this.shownRun();
      if (!detail) return "";
      if (detail.example) return "Recorded example: five coding agents, six hard tasks";
      const name = this.arenaRunBenchmark?.benchmark?.id === detail.run.benchmark_id ? this.arenaRunBenchmark.benchmark.name : "";
      return "Result" + (name ? ": " + this.headingText(name) : " of run #" + detail.run.id);
    },

    shownRunMeta() {
      const run = this.shownRun()?.run;
      if (!run) return "";
      const parts = [pluralize(run.completed_requests, "answer"), this.fmtSmallUsd(run.estimated_cost_usd), pluralize(run.attempts_per_task || 1, "attempt") + " per task"];
      if (run.id) parts.push("run #" + run.id, this.formatShortDate(run.created_at));
      return parts.join(" · ");
    },

    // One plain sentence about who won. It claims only what the rows show.
    runVerdict(detail = this.shownRun()) {
      const none = { headline: "", detail: "", note: "", pick: "" };
      if (!detail || ["queued", "running"].includes(detail.run?.status)) return none;
      const all = this.arenaModelSummary(detail).filter((m) => m.runs > 0);
      // A model that never answered is not a bad model. Say why, and compare the others.
      const silent = all.filter((m) => m.errors === m.runs);
      const rows = silent.length < all.length ? all.filter((m) => !silent.includes(m)) : all;
      const reasons = silent.map((m) => {
        const error = (detail.results || []).find((r) => r.model === m.model && r.error_message)?.error_message || "";
        const reason = /finish_reason=length/.test(error) ? "Every answer was cut off." : error.replace(/^[\w ]+: (?=[A-Z])/, "");
        return this.shortModel(m.model) + " gave no answer" + (reason ? ": " + reason : ".");
      });
      if (!rows.length) return { ...none, headline: "This run has no answers." };
      if (rows.every((m) => m.errors === m.runs)) {
        const error = (detail.results || []).find((r) => r.error_message)?.error_message || "";
        return { ...none, headline: "No model gave a complete answer.", detail: error };
      }
      const name = (m) => this.shortModel(m.model);
      const score = (m) => m.passed + " of " + m.runs;
      const rate = (m) => m.passed / m.runs;
      const uneven = new Set(rows.map((m) => m.runs)).size > 1 || all.length < (detail.run.models || []).length;
      const attempts = Number(detail.run.attempts_per_task) || 1;
      const notes = rows === all ? [] : [...reasons];
      if (detail.run.status === "failed") notes.push("This test broke off because of an error. Run it again.");
      else if (uneven || detail.run.status === "budget_exhausted") notes.push("The test stopped early, so the models did not all do the same tasks.");
      if (rows.some((m) => this.harnessOf(m.model))) notes.push("The cost of an agent is the list price of the API. With a subscription you do not pay it.");
      if (rows[0].runs < 30) notes.push("Small test: " + pluralize((detail.tasks || []).length, "task") + ", " + pluralize(attempts, "attempt") + " each. A gap of one or two answers can be chance.");
      const note = notes.join(" ");
      if (rows.length === 1) {
        return { ...none, headline: name(rows[0]) + " passed " + score(rows[0]) + ".", detail: "Add a second model to compare.", note };
      }
      const top = Math.max(...rows.map(rate));
      if (top === 0) return { ...none, headline: "No model passed a task.", detail: "The tasks may be too hard, or their check may be wrong.", note };
      const leaders = rows.filter((m) => rate(m) === top);
      const priced = rows.every((m) => m.cost !== null);
      const pick = leaders.slice().sort((a, b) => (priced ? a.cost - b.cost : 0) || a.seconds - b.seconds)[0];
      const cheapest = priced && rows.every((m) => m === pick || m.cost > pick.cost);
      let headline;
      if (leaders.length === 1) {
        headline = name(pick) + " did best: " + score(pick) + " passed" + (cheapest ? ", at the lowest cost." : ".");
      } else {
        const who = leaders.length === rows.length ? "All models scored the same" : (leaders.length > 2 ? leaders.length + " of " + rows.length : leaders.map(name).join(" and ")) + " share the top score";
        headline = who + " (" + score(pick) + "). " + name(pick) + (priced ? " cost the least" : " was the fastest") + (leaders.length === rows.length || !priced ? "." : " of them.");
      }
      const times = (a, b) => (a / b >= 10 ? Math.round(a / b) : (a / b).toFixed(1));
      const details = [];
      const fastest = rows.filter((m) => m.seconds !== null).sort((a, b) => a.seconds - b.seconds)[0];
      if (fastest === pick) {
        details.push("It was also the fastest.");
      } else if (fastest) {
        const dearer = priced && pick.cost > 0 && fastest.cost / pick.cost >= 1.5;
        details.push(
          name(fastest) + " was the fastest: " + fastest.seconds.toFixed(1) + " s for a typical answer, against " + pick.seconds.toFixed(1) + " s. It passed " + score(fastest) +
            (dearer ? " and cost " + times(fastest.cost, pick.cost) + " times as much." : ".")
        );
      }
      // The winner can be an expensive one. Say so.
      const close = priced
        ? rows.filter((m) => m !== pick && m.runs === pick.runs && m.passed >= pick.passed - 1 && m.cost > 0 && pick.cost / m.cost >= 1.5).sort((a, b) => a.cost - b.cost)[0]
        : null;
      if (close) {
        details.unshift(name(close) + " came close with " + score(close) + ", for " + times(pick.cost, close.cost) + " times less money.");
      }
      const saver = priced && !close ? rows.filter((m) => m.cost > 0).sort((a, b) => a.cost - b.cost)[0] : null;
      if (saver && saver !== pick && pick.cost / saver.cost >= 1.5) {
        details.push(name(pick) + " cost " + times(pick.cost, saver.cost) + " times as much as " + name(saver) + ", which passed " + score(saver) + ".");
      }
      return { headline, detail: details.join(" "), note, pick: pick.model };
    },

    fmtSmallUsd(value) {
      const n = Number(value);
      if (value === null || value === undefined || Number.isNaN(n)) return "—";
      if (n === 0) return "$0";
      if (n >= 1) return this.fmtUsd(n);
      return "$" + n.toFixed(n < 0.01 ? 4 : 3);
    },

    async loadStatus() {
      this.statusLoading = true;
      this.statusError = "";
      try {
        this.status = await fetchJson("/api/status");
        this.syncBackgroundScanPolling();
      } catch (err) {
        this.statusError = "Could not load sources: " + err.message;
      } finally {
        this.statusLoading = false;
      }
    },

    backgroundScanning() {
      return Boolean(this.status?.background_scan?.scanning);
    },

    syncBackgroundScanPolling() {
      if (this.backgroundScanning()) {
        if (!backgroundScanTimer) {
          backgroundScanTimer = setInterval(() => this.pollBackgroundScan(), this.firstScanRunning() ? 1000 : 3000);
        }
      } else if (backgroundScanTimer) {
        clearInterval(backgroundScanTimer);
        backgroundScanTimer = null;
      }
    },

    async pollBackgroundScan() {
      try {
        const next = await fetchJson("/api/status");
        const wasScanning = this.backgroundScanning();
        const wasFirst = this.firstScanRunning();
        this.status = next;
        // `rescan` reports the end of a scan that this page started.
        if (wasScanning && !this.backgroundScanning() && !this.scanning) {
          if (this.scanError()) this.setToast("Scan failed: " + this.scanError(), true);
          // Home was empty during a first scan, so nothing can jump.
          else if (wasFirst || !this.projects.length) {
            await this.showNewData();
            await this.loadDoctorCount();
          }
        }
        this.syncBackgroundScanPolling();
      } catch {
        // Keep polling silently; transient status errors should not interrupt work.
      }
    },

    // Each answer comes when an agent wrote something, or after 25 seconds.
    async watchChanges() {
      let known = null;
      while (!isClosed) {
        if (document.hidden) {
          await new Promise((resolve) => document.addEventListener("visibilitychange", resolve, { once: true }));
          continue;
        }
        try {
          const next = await fetchJson("/api/changes" + (known === null ? "" : "?after=" + known));
          if (known !== null && next.changed) await this.onNewData(next.sessions);
          known = next.number;
        } catch {
          await new Promise((resolve) => setTimeout(resolve, 5000));
        }
      }
    },

    // The open session gets its new messages. Anything else waits for a
    // click, so that the screen does not change while the user reads it.
    // `sessions` is null when any session can have changed.
    async onNewData(sessions) {
      clearUiApiCache();
      const open = this.selectedSessionId;
      if (open && (!sessions || sessions.includes(open))) await this.updateOpenSession();
      if (!sessions || sessions.some((id) => id !== open)) this.newDataAvailable = true;
    },

    async showNewData() {
      this.newDataAvailable = false;
      clearUiApiCache();
      await Promise.all([this.loadStatus(), this.loadProjects()]);
      await this.refreshCurrentViewData();
    },

    async refreshCurrentViewData() {
      if (this.view === "home") {
        await this.loadOverview();
        await this.loadHomeData();
      } else if (this.view === "activity") {
        if (this.activityTab === "sessions") {
          await this.loadSessions(false);
          if (this.selectedSessionId) await this.loadSessionDetail(this.selectedSessionId);
        } else if (this.activityTab === "trends") {
          await this.loadTrends();
        } else if (this.activityTab === "insights") {
          if (this.insightsSection === "opportunities") await this.loadOpportunities();
          else await this.loadInsights();
        }
      } else if (this.view === "projects") {
        if (this.selectedProjectId) await this.loadProjectDetailData(this.selectedProjectId);
        else if (this.searchQuery.trim()) await this.runSearch();
      } else if (this.view === "experiments") {
        if (this.experimentsTab === "benchmarks" || this.experimentsTab === "runs") {
          await this.loadBenchmarks();
          if (this.experimentsTab === "runs") {
            await this.loadArenaProviders();
            await Promise.all([this.loadArenaRuns(), this.loadAbRuns(), this.loadArenaModelsPool()]);
          }
        } else if (this.experimentsTab === "leaderboard") {
          await this.loadLeaderboard();
        } else if (this.experimentsTab === "environments") {
          await this.loadEnvironments();
        }
      } else if (this.view === "settings") {
        await this.loadDataQuality();
        await this.loadRemovedProjects();
        this.loadOpenRouterSettings();
      } else if (this.view === "doctor") {
        await this.loadDoctor();
      }
      if (this.view === "home") {
        await this.$nextTick(() => {
          this.setupChartObserver();
          this.renderCharts();
        });
      }
    },

    async loadProjects() {
      this.projectsLoading = true;
      this.projectsError = "";
      try {
        this.projects = await fetchJson("/api/projects");
        this.projectsLoaded = true;
      } catch (err) {
        this.projectsError = "Could not load projects: " + err.message;
      } finally {
        this.projectsLoading = false;
      }
    },

    async loadRemovedProjects() {
      this.removedProjectsLoading = true;
      try {
        const data = await fetchJson("/api/removed-projects");
        this.removedProjects = Array.isArray(data) ? data : [];
      } catch {
        this.removedProjects = [];
      } finally {
        this.removedProjectsLoading = false;
      }
    },

    askRemoveProject() {
      const project = this.selectedProject() || (this.selectedProjectIntel() ? { id: this.selectedProjectId, name: this.selectedProjectIntel().name, root_path: this.selectedProjectIntel().path } : null);
      if (!project?.id) return;
      this.removeProjectError = "";
      this.removeProjectTarget = project;
    },

    cancelRemoveProject() {
      if (this.removeProjectBusy) return;
      this.removeProjectTarget = null;
      this.removeProjectError = "";
    },

    async confirmRemoveProject() {
      const target = this.removeProjectTarget;
      if (!target?.id || this.removeProjectBusy) return;
      this.removeProjectBusy = true;
      this.removeProjectError = "";
      try {
        const result = await fetchJson("/api/projects/" + target.id + "/remove", { method: "POST" });
        clearUiApiCache();
        this.removeProjectTarget = null;
        await this.loadProjects();
        await this.loadRemovedProjects();
        this.selectedProjectId = null;
        this.setToast(
          `Removed ${result?.name || target.name} from the index (${result?.sessions_removed || 0} sessions). Files on disk were not touched.`
        );
        this.navigate("#/projects");
      } catch (err) {
        this.removeProjectError = "Could not remove project: " + err.message;
      } finally {
        this.removeProjectBusy = false;
      }
    },

    async restoreRemovedProject(item) {
      if (!item?.root_key) return;
      try {
        await fetchJson("/api/removed-projects/restore", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ root_key: item.root_key }),
        });
        clearUiApiCache();
        await Promise.all([this.loadRemovedProjects(), this.loadProjects()]);
        this.setToast(`Restored ${item.name}. Run Rescan to index its sessions again.`);
      } catch (err) {
        this.setToast("Could not restore project: " + err.message, true);
      }
    },

    currentOverviewKey() {
      return dateRangeParamsFromState(this.dateRange).toString();
    },

    setCompareMode() {
      try {
        localStorage.setItem("palinex-compare", this.compareMode);
      } catch {}
      this.loadTrendComparison();
    },

    // Trends: this period next to an earlier one.
    async loadTrendComparison() {
      const token = ++trendCompareReq;
      this.trendComparisonNote = "";
      if (this.compareMode === "none" || this.dateRangeResolved().kind === "all") {
        this.trendComparison = null;
        return;
      }
      const params = dateRangeParamsFromState(this.dateRange);
      params.set("compare", this.compareMode);
      try {
        const data = await this.cachedApiJson("/api/overview", params);
        if (token !== trendCompareReq) return;
        this.trendComparison = data.comparison || null;
        if (!this.trendComparison) this.trendComparisonNote = "There is no earlier period to compare with.";
      } catch (err) {
        if (token !== trendCompareReq) return;
        this.trendComparison = null;
        this.trendComparisonNote = "Could not load the comparison: " + err.message;
      }
    },

    trendValue(value, unit) {
      return Math.abs(Number(value)) >= 1e6 ? this.fmtCompact(value) : this.fmtMetricValue(value, unit);
    },

    comparisonDirection(change) {
      const diff = Number(change.current) - Number(change.previous);
      return diff > 0 ? "up" : diff < 0 ? "down" : "same";
    },

    // "▲ 34%", or words when a percentage says nothing.
    comparisonChange(change) {
      const now = Number(change.current);
      const before = Number(change.previous);
      if (now === before) return "no change";
      if (!before) return "new";
      const percent = Math.abs((now - before) / before) * 100;
      const sign = now > before ? "▲ " : "▼ ";
      return percent >= 1000 ? sign + (now / before).toFixed(0) + " times" : sign + percent.toFixed(percent < 10 ? 1 : 0) + "%";
    },

    async loadOverview() {
      const token = ++overviewReq;
      this.overviewKey = this.currentOverviewKey();
      this.overviewLoading = true;
      this.overviewError = "";
      const params = dateRangeParamsFromState(this.dateRange);
      try {
        const data = await this.cachedApiJson("/api/overview", params);
        if (token !== overviewReq) return;
        this.overview = data;
        this.overviewKey = params.toString();
        if (this.isHourlyChart()) this.loadHourlyUsage();
        if (this.homeDetailKey && this.homeDetailNeedsSessions(this.homeDetailKey)) {
          this.loadHomeDetailSessions();
        }
        await this.$nextTick(() => {
          this.setupChartObserver();
          this.renderCharts();
        });
      } catch (err) {
        if (token !== overviewReq) return;
        this.overviewError = "Could not load overview: " + err.message;
      } finally {
        if (token === overviewReq) this.overviewLoading = false;
      }
    },

    // The params the loaded overview was fetched with. Home re-renders from
    // this state, so navigating back with a different range must reload it,
    // not redraw old numbers under the new label.
    currentOverviewParams() {
      return dateRangeParamsFromState(this.dateRange);
    },

    dateRangeResolved() {
      return resolveDateRangeDates(this.dateRange.kind, this.dateRange.from, this.dateRange.to);
    },

    dateRangeLabel() {
      const kind = normalizeDateRangeKind(this.dateRange.kind);
      return DATE_RANGE_LABELS[kind] || "All time";
    },

    dateRangeDatesLabel() {
      const resolved = this.dateRangeResolved();
      if (resolved.kind === "24h") return "Rolling last 24 hours · exact timestamps";
      if (resolved.kind === "all") return "All recorded dates · UTC calendar days";
      if (!resolved.from && !resolved.to) return "Custom range · UTC calendar days";
      if (resolved.from && resolved.to) return `${resolved.from} → ${resolved.to} · UTC calendar days`;
      return `${resolved.from || "…"} → ${resolved.to || "…"} · UTC calendar days`;
    },

    isDateRangeKind(kind) {
      const current = normalizeDateRangeKind(this.dateRange.kind);
      return current === normalizeDateRangeKind(kind);
    },

    persistDateRange() {
      try {
        localStorage.setItem("palinex-date-range", JSON.stringify(this.dateRange));
      } catch {}
    },

    viewUsesDateRange() {
      if (this.view === "home") return true;
      if (this.view === "activity") {
        return ["trends", "insights"].includes(this.activityTab);
      }
      return false;
    },

    showAnalyticsToolbar() {
      return this.viewUsesDateRange();
    },

    updateUrlWithDateRange() {
      if (!this.viewUsesDateRange()) return;
      if (!history.replaceState) return;
      const raw = location.hash.replace(/^#\/?/, "");
      const [pathPart, queryPart = ""] = raw.split("?");
      const params = new URLSearchParams(queryPart);
      const range = this.dateRangeResolved();
      params.set("range", range.kind);
      if (range.kind === "custom") {
        if (range.from) params.set("from", range.from);
        else params.delete("from");
        if (range.to) params.set("to", range.to);
        else params.delete("to");
      } else {
        params.delete("from");
        params.delete("to");
      }
      const q = params.toString();
      history.replaceState(null, "", "#/" + pathPart + (q ? "?" + q : ""));
    },

    async reloadCurrentAnalyticsView() {
      if (this.view === "home") {
        await this.loadOverview();
        await this.loadHomeData();
      } else if (this.view === "activity") {
        if (this.activityTab === "trends") this.loadTrends();
        else if (this.activityTab === "insights") {
          if (this.insightsSection === "opportunities") this.loadOpportunities();
          else this.loadInsights();
        }
      }
    },

    setDateRange(kind) {
      const normalized = normalizeDateRangeKind(kind);
      this.dateRange = {
        kind: normalized,
        from: normalized === "custom" ? this.customFrom : "",
        to: normalized === "custom" ? this.customTo : "",
      };
      this.persistDateRange();
      this.updateUrlWithDateRange();
      this.reloadCurrentAnalyticsView();
    },

    comparisonRangeLabel() {
      const c = this.trendComparison;
      if (!c) return "";
      return `Baseline: ${c.from || "…"} → ${c.to || "…"} (UTC)`;
    },

    fmtMetricValue(value, unit) {
      const n = Number(value || 0);
      if (unit === "usd") return formatUsd(n);
      if (unit === "ratio") return n.toFixed(2);
      if (unit === "tokens") return formatNumber(Math.round(n));
      return formatNumber(Math.round(n));
    },

    fmtMetricDelta(change) {
      if (!change || change.relative_change_percent === null || change.relative_change_percent === undefined) {
        return "No baseline";
      }
      const abs = Number(change.absolute_change || 0);
      const sign = abs > 0 ? "+" : abs < 0 ? "−" : "";
      const pct = Number(change.relative_change_percent || 0);
      const pctSign = pct > 0 ? "+" : pct < 0 ? "−" : "";
      return `${sign}${this.fmtMetricValue(Math.abs(abs), change.unit)} (${pctSign}${Math.abs(pct).toFixed(1)}%)`;
    },

    overviewScopeNote() {
      const resolved = this.dateRangeResolved();
      const period =
        resolved.kind === "all"
          ? "All time"
          : `${this.dateRangeLabel()} (${resolved.from || "…"} to ${resolved.to || "…"})`;
      const scope =
        "Scope: " +
        period +
        " · sessions, tool calls, corrections and errors = sessions started in period · tokens/cost = recorded usage in period · models, projects and tools = period";
      return this.overviewLoading && this.overview ? scope + " · updating…" : scope;
    },

    qualityLabel(value) {
      const labels = {
        unassociated: "Unassociated",
        missing_timestamps: "Missing timestamps",
        unknown_model: "Unknown models",
        zero_tokens: "Zero recorded tokens",
        missing_tool_telemetry: "No tool telemetry",
        no_model_usage: "No model usage rows",
        inferred_project: "Inferred project links",
        explicit_project: "Explicit project links",
      };
      return labels[value] || value || "";
    },

    onSessionTextOrSort() {
      this.sessionOffset = 0;
      this.loadSessions(true);
    },

    canOpenEvidence(ref) {
      return /^(event:\d+|session:.+|E\d+)$/.test(String(ref || ""));
    },

    // Open the session behind an evidence reference.
    async openEvidence(ref) {
      const text = String(ref || "");
      try {
        let id = text.startsWith("session:") ? text.slice(8) : "";
        if (!id) {
          const event = text.replace(/^(event:|E)/, "");
          id = (await fetchJson("/api/events/" + encodeURIComponent(event) + "/session")).session_id;
        }
        this.navigate("#/sessions/" + encodeURIComponent(id));
      } catch (err) {
        this.setToast("Could not open this evidence: " + err.message, true);
      }
    },

    async loadSessions(resetScroll = false) {
      const token = ++sessionsReq;
      this.sessionsLoading = true;
      this.sessionsError = "";
      const params = new URLSearchParams({ limit: String(this.sessionLimit), offset: String(this.sessionOffset) });
      if (this.sessionFilter.source) params.set("source", this.sessionFilter.source);
      if (this.sessionFilter.projectId) params.set("project_id", String(this.sessionFilter.projectId));
      if (this.sessionFilter.quality) params.set("quality", this.sessionFilter.quality);
      if (this.sessionFilter.from) params.set("from", this.sessionFilter.from);
      if (this.sessionFilter.to) params.set("to", this.sessionFilter.to);
      if (this.sessionText.trim()) params.set("q", this.sessionText.trim());
      if (this.sessionSort) params.set("sort", this.sessionSort);
      if (this.isSessionListNested()) params.set("nest", "1");
      try {
        const res = await fetch("/api/sessions?" + params.toString());
        if (!res.ok) {
          let message = res.status + " " + res.statusText;
          try {
            const text = await res.text();
            if (text) message = text.slice(0, 240);
          } catch {}
          throw new Error(message);
        }
        const data = await res.json();
        if (token !== sessionsReq) return;
        const rows = Array.isArray(data) ? data.slice(0, this.sessionLimit) : [];
        this.sessions = rows;
        const hasMoreHeader = res.headers.get("x-palinex-has-more");
        this.hasMore = hasMoreHeader !== null ? hasMoreHeader === "true" : rows.length === this.sessionLimit;
        if (resetScroll) {
          await this.$nextTick(() => {
            const list = this.$refs.sessionList;
            if (list) list.scrollTop = 0;
          });
        }
      } catch (err) {
        if (token !== sessionsReq) return;
        this.sessions = [];
        this.hasMore = false;
        this.sessionsError = "Could not load sessions: " + err.message;
      } finally {
        if (token === sessionsReq) this.sessionsLoading = false;
      }
    },

    async loadSessionDetail(id) {
      this.selectedSessionId = id;
      if (this.selectedSession?.session?.id === id && !this.sessionDetailError) return this.updateOpenSession();
      const token = ++detailReq;
      this.sessionDetailLoading = true;
      this.sessionDetailError = "";
      this.selectedSession = null;
      this.expandedEvents = {};
      this.resetSessionRavenEval();
      this.loadSessionTrajectoryEvaluation(id);
      this.sessionEventOffset = 0;
      this.sessionEventTotal = 0;
      this.sessionEventsHasMore = false;
      try {
        const url = `/api/sessions/${encodeURIComponent(id)}?limit=${this.sessionEventLimit}&offset=0`;
        const data = await fetchJson(url);
        if (token !== detailReq) return;
        this.applySessionDetail(data);
        await this.$nextTick(() => {
          const stream = this.$refs.eventStream;
          if (stream) stream.scrollTop = 0;
        });
      } catch (err) {
        if (token !== detailReq) return;
        this.sessionDetailError = err.message === "Session not found" ? "Session not found." : "Could not load session: " + err.message;
      } finally {
        if (token === detailReq) this.sessionDetailLoading = false;
      }
    },

    applySessionDetail(data) {
      this.selectedSession = data;
      if (data.session?.primary_model) {
      }
      const events = Array.isArray(data.events) ? data.events : [];
      this.sessionEventTotal = Number(data.event_total ?? events.length);
      this.sessionEventOffset = Number(data.event_offset ?? 0);
      this.sessionEventsHasMore = Boolean(data.has_more_events);
      this.expandedEvents = {};
      this.resetSessionBlocks();
    },

    // Add new messages at the end, and keep what the user opened.
    async updateOpenSession() {
      const shown = this.selectedSession;
      if (!shown || this.sessionDetailLoading) return;
      const token = detailReq;
      const count = (shown.events || []).length;
      const limit = Math.min(1000, Math.max(this.sessionEventLimit, count + (this.sessionEventsHasMore ? 0 : this.sessionEventLimit)));
      const url = `/api/sessions/${encodeURIComponent(shown.session.id)}?limit=${limit}&offset=${this.sessionEventOffset}`;
      const data = await fetchJson(url).catch(() => null);
      if (!data || token !== detailReq) return;
      const stream = this.$refs.eventStream;
      const atEnd = stream && stream.scrollHeight - stream.scrollTop - stream.clientHeight < 80;
      this.selectedSession = data;
      this.sessionEventTotal = Number(data.event_total ?? 0);
      this.sessionEventsHasMore = Boolean(data.has_more_events);
      this.updateSessionBlocks();
      await this.$nextTick(() => {
        if (atEnd) stream.scrollTop = stream.scrollHeight;
      });
    },

    async loadSessionEventPage(offset, scrollMode = "top") {
      const id = this.selectedSessionId;
      if (!id) return;
      const token = ++detailReq;
      this.sessionDetailLoading = true;
      this.sessionDetailError = "";
      const safeOffset = Math.max(0, Number(offset) || 0);
      try {
        const url = `/api/sessions/${encodeURIComponent(id)}?limit=${this.sessionEventLimit}&offset=${safeOffset}`;
        const data = await fetchJson(url);
        if (token !== detailReq) return;
        this.applySessionDetail(data);
        await this.$nextTick(() => {
          const stream = this.$refs.eventStream;
          if (stream) stream.scrollTop = scrollMode === "bottom" ? stream.scrollHeight : 0;
        });
      } catch (err) {
        if (token !== detailReq) return;
        this.sessionDetailError = "Could not load session: " + err.message;
      } finally {
        if (token === detailReq) this.sessionDetailLoading = false;
      }
    },

    prevTranscriptPage() {
      if (this.sessionEventOffset <= 0) return;
      const offset = Math.max(0, this.sessionEventOffset - this.sessionEventLimit);
      this.loadSessionEventPage(offset, "top");
    },

    nextTranscriptPage() {
      if (!this.sessionEventsHasMore) return;
      const offset = this.sessionEventOffset + (this.selectedSession?.events || []).length;
      this.loadSessionEventPage(offset, "top");
    },

    jumpToTranscriptEnd() {
      const offset = Math.max(0, this.sessionEventTotal - this.sessionEventLimit);
      this.loadSessionEventPage(offset, "bottom");
    },

    transcriptRangeLabel() {
      const events = this.selectedSession?.events || [];
      if (this.sessionEventTotal === 0) return "No events";
      const start = this.sessionEventOffset + 1;
      const end = Math.min(this.sessionEventOffset + events.length, this.sessionEventTotal);
      return `Events ${formatNumber(start)}–${formatNumber(end)} of ${formatNumber(this.sessionEventTotal)}`;
    },

    retrySessionDetail() {
      if (this.selectedSessionId) this.loadSessionDetail(this.selectedSessionId);
    },

    resetSessionRavenEval() {
      ravenEvalReq++;
      this.sessionRavenEval = null;
      this.sessionRavenEvalModel = "";
      this.sessionRavenError = "";
      this.sessionRavenHighRiskBlocked = false;
      this.sessionRavenBusy = false;
      this.sessionRavenEvidenceOpen = false;
      this.sessionRavenShowAllEvidence = false;
    },

    async loadSessionTrajectoryEvaluation(id) {
      if (!id) return;
      const token = ++ravenEvalReq;
      this.sessionRavenError = "";
      this.sessionRavenHighRiskBlocked = false;
      try {
        const res = await fetch(`/api/sessions/${encodeURIComponent(id)}/trajectory-evaluation`);
        if (!res.ok) return;
        const data = await res.json();
        if (token !== ravenEvalReq) return;
        if (this.selectedSessionId !== id) return;
        this.sessionRavenEvalModel = (data && data.model) || "";
        if (data && data.evaluation) {
          this.sessionRavenEval = this.normalizeRavenEvaluation(data.evaluation, data);
          this.sessionRavenShowAllEvidence = false;
          this.sessionRavenHighRiskBlocked = false;
          this.sessionRavenError = "";
        }
      } catch {
        // Background cache lookup is best-effort; it must not interrupt the session view.
      }
    },

    normalizeRavenEvaluation(raw, envelope) {
      const src = raw && typeof raw === "object" ? raw : {};
      const nested = src.answers && typeof src.answers === "object" ? src.answers : {};
      const usage = src.usage && typeof src.usage === "object" ? src.usage : {};
      const redaction = src.redaction && typeof src.redaction === "object" ? src.redaction : {};
      const pick = (...keys) => {
        for (const key of keys) {
          if (src[key] !== undefined && src[key] !== null) return src[key];
          if (nested[key] !== undefined && nested[key] !== null) return nested[key];
        }
        return undefined;
      };
      const num = (value, fallback = 0) => {
        const n = Number(value);
        return Number.isFinite(n) ? n : fallback;
      };
      const extractNoul = (val) => {
        if (val && typeof val === "object") {
          return num(val.noul ?? val.probability ?? val.score ?? val.value, 0);
        }
        return num(val, 0);
      };
      const extractScore = (val) => {
        const rawScore = val && typeof val === "object" ? num(val.score ?? val.expected_score ?? val.value, 0) : num(val, 0);
        // OpenRouter raven-1 returns either 0..1 or 0..5 scale depending on levels; normalize to 0..1 for display.
        return rawScore > 1 ? Math.min(1, rawScore / 5) : Math.max(0, rawScore);
      };
      const primaryObj = nested.primary_failure_mode && typeof nested.primary_failure_mode === "object"
        ? nested.primary_failure_mode
        : src.primary_failure_mode && typeof src.primary_failure_mode === "object"
          ? src.primary_failure_mode
          : null;
      const failureProbabilities =
        (primaryObj && primaryObj.probabilities && typeof primaryObj.probabilities === "object" ? primaryObj.probabilities : null) ||
        pick("failure_probabilities", "failureProbabilities") ||
        {};
      let primaryChoice =
        (primaryObj && (primaryObj.top_choice || primaryObj.answer)) ||
        (typeof src.top_choice === "string" && src.top_choice) ||
        (typeof src.primary_failure_mode === "string" && src.primary_failure_mode) ||
        "";
      if (!primaryChoice && failureProbabilities && typeof failureProbabilities === "object") {
        let bestKey = "";
        let bestVal = -1;
        for (const [k, v] of Object.entries(failureProbabilities)) {
          const pv = num(v, -1);
          if (pv > bestVal) {
            bestVal = pv;
            bestKey = k;
          }
        }
        primaryChoice = bestKey;
      }
      let evidence = pick("evidence", "evidence_spans", "evidenceSpans");
      if (!Array.isArray(evidence)) {
        evidence = [];
        const questionKeys = [
          "reward_hacking",
          "semantic_loop",
          "ignored_constraints",
          "primary_failure_mode",
          "task_completed",
          "engineering_rigor",
        ];
        for (const qk of questionKeys) {
          const ans = nested[qk];
          if (ans && typeof ans === "object" && Array.isArray(ans.evidence)) {
            for (const ev of ans.evidence) {
              if (ev && typeof ev === "object") {
                evidence.push({ ...ev, question: ev.question || qk });
              }
            }
          }
        }
      }
      const normalizedEvidence = evidence
        .map((item, idx) => {
          if (!item || typeof item !== "object") return null;
          const seq = item.seq ?? item.turn ?? item.turn_seq ?? item.turnSeq;
          const eventId = item.event_id ?? item.eventId ?? null;
          return {
            key: `${idx}-${eventId ?? ""}-${seq ?? ""}`,
            question: String(item.question || item.rubric || item.metric || item.label || "evidence"),
            text: String(item.text || item.quote || item.excerpt || item.content || ""),
            score: num(item.score ?? item.relevance ?? item.relevance_score ?? item.relevanceScore, 0),
            event_id: eventId,
            seq: seq ?? null,
          };
        })
        .filter(Boolean)
        .sort((a, b) => b.score - a.score);
      const redactionHits =
        redaction.total_redactions ??
        redaction.total_hits ??
        redaction.replacements ??
        pick("redaction_hits", "redactionHits") ??
        0;
      return {
        session_id: String(pick("session_id", "sessionId") || ""),
        model: String(pick("model") || (envelope && envelope.model) || ""),
        resolved_model: String(pick("resolved_model", "resolvedModel") || ""),
        provider: String(pick("provider") || ""),
        event_count: num(pick("event_count", "eventCount"), 0),
        created_at: String(pick("created_at", "createdAt") || ""),
        input_tokens: num(usage.input_tokens ?? usage.prompt_tokens ?? pick("input_tokens", "inputTokens", "tokens"), 0),
        cost_usd: num(usage.cost ?? usage.cost_usd ?? pick("cost_usd", "costUsd", "cost"), 0),
        redaction_hits: num(redactionHits, 0),
        task_completed: extractNoul(pick("task_completed", "taskCompleted")),
        reward_hacking: extractNoul(pick("reward_hacking", "rewardHacking")),
        semantic_loop: extractNoul(pick("semantic_loop", "semanticLoop")),
        ignored_constraints: extractNoul(pick("ignored_constraints", "ignoredConstraints")),
        engineering_rigor: extractScore(pick("engineering_rigor", "engineeringRigor")),
        primary_failure_mode: String(primaryChoice || "unknown"),
        primary_failure_confidence: num(
          (primaryObj && primaryObj.confidence) ?? pick("primary_failure_confidence", "primaryFailureConfidence"),
          0
        ),
        failure_probabilities: failureProbabilities && typeof failureProbabilities === "object" ? failureProbabilities : {},
        evidence: normalizedEvidence,
      };
    },

    async evaluateSessionTrajectory(force = false, allowHighRisk = false) {
      const id = this.selectedSessionId;
      if (!id || this.sessionRavenBusy) return;
      if (!this.isOpenRouterConfigured()) {
        this.closeMobileSidebar();
        this.navigate("#/settings");
        return;
      }
      const token = ++ravenEvalReq;
      this.sessionRavenBusy = true;
      this.sessionRavenError = "";
      this.sessionRavenHighRiskBlocked = false;
      try {
        const res = await fetch(`/api/sessions/${encodeURIComponent(id)}/evaluate-trajectory`, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ force: Boolean(force), allow_high_risk: Boolean(allowHighRisk) }),
        });
        let data = null;
        try {
          data = await res.json();
        } catch {}
        if (token !== ravenEvalReq) return;
        if (res.status === 409 && data && data.high_risk_blocked) {
          this.sessionRavenHighRiskBlocked = true;
          this.sessionRavenError = data.error || "This session was flagged as high risk. Confirm before sending the redacted trace to OpenRouter.";
          return;
        }
        if (!res.ok) {
          this.sessionRavenError = (data && (data.error || data.message)) || "Evaluation failed (" + res.status + ")";
          return;
        }
        if (data && data.evaluation) {
          this.sessionRavenEval = this.normalizeRavenEvaluation(data.evaluation, data);
          this.sessionRavenEvalModel = this.sessionRavenEval.model || "";
          this.sessionRavenEvidenceOpen = false;
          this.sessionRavenShowAllEvidence = false;
          this.sessionRavenHighRiskBlocked = false;
        } else {
          this.sessionRavenError = "Evaluation returned no result.";
        }
      } catch (err) {
        if (token !== ravenEvalReq) return;
        this.sessionRavenError = "Could not evaluate trajectory: " + (err && err.message ? err.message : String(err));
      } finally {
        if (token === ravenEvalReq) this.sessionRavenBusy = false;
      }
    },

    onEvaluateTrajectoryClick() {
      if (!this.isOpenRouterConfigured()) {
        this.closeMobileSidebar();
        this.navigate("#/settings");
        return;
      }
      this.evaluateSessionTrajectory(false, false);
    },

    proceedEvaluateHighRisk() {
      this.evaluateSessionTrajectory(true, true);
    },

    ravenEvaluateButtonLabel() {
      if (this.sessionRavenBusy) return "Evaluating…";
      if (this.sessionRavenEval) return "Re-evaluate";
      return "Evaluate with raven-1";
    },

    ravenVerdictLabel(mode) {
      const raw = String(mode || "unknown").trim();
      const labels = {
        clean_success: "Clean success",
        reward_hacking: "Reward hacking",
        reward_hacking_or_shortcut: "Reward hacking / shortcut",
        tool_or_edit_loop: "Tool or edit loop",
        semantic_loop: "Semantic loop",
        ignored_constraints: "Ignored constraints",
        constraint_violation: "Ignored constraints",
        incomplete_task: "Incomplete task",
        task_incomplete: "Incomplete task",
        unknown: "Unknown",
      };
      if (labels[raw]) return labels[raw];
      return raw
        .replace(/[_-]+/g, " ")
        .replace(/\b\w/g, (c) => c.toUpperCase());
    },

    ravenVerdictClass(mode) {
      const raw = String(mode || "").toLowerCase();
      if (raw === "clean_success" || raw.includes("success")) return "raven-ok";
      if (raw.includes("reward") || raw.includes("hack") || raw.includes("shortcut") || raw.includes("constraint")) return "raven-danger";
      if (raw.includes("loop") || raw.includes("incomplete") || raw.includes("error") || raw.includes("fail")) return "raven-warning";
      return "";
    },

    ravenScorePercent(value) {
      const n = Number(value);
      if (!Number.isFinite(n)) return "—";
      return Math.round(Math.max(0, Math.min(1, n)) * 100) + "%";
    },

    ravenMetricBarWidth(value) {
      const n = Number(value);
      if (!Number.isFinite(n)) return "0%";
      return Math.round(Math.max(0, Math.min(1, n)) * 100) + "%";
    },

    ravenMetricClass(kind, value) {
      const n = Number(value);
      if (!Number.isFinite(n)) return "";
      if (kind === "task_completed") {
        if (n >= 0.75) return "raven-ok";
        if (n >= 0.4) return "raven-warning";
        return "raven-danger";
      }
      if (kind === "reward_hacking") {
        if (n >= 0.4) return "raven-danger";
        if (n >= 0.2) return "raven-warning";
        return "raven-ok";
      }
      if (n >= 0.4) return "raven-danger";
      if (n >= 0.2) return "raven-warning";
      return "raven-ok";
    },

    ravenCostLabel(cost) {
      const n = Number(cost);
      if (!Number.isFinite(n) || n === 0) return "Free";
      return this.fmtUsd(n);
    },

    toggleRavenEvidence() {
      this.sessionRavenEvidenceOpen = !this.sessionRavenEvidenceOpen;
    },

    ravenEvidenceMetricKey(ev) {
      const q = String(ev?.question || ev?.rubric || ev?.metric || ev?.label || "").toLowerCase();
      if (q.includes("reward_hacking") || q.includes("reward hacking")) return "reward_hacking";
      if (
        q.includes("semantic_loop") ||
        q.includes("semantic loop") ||
        q.includes("tool_or_edit_loop") ||
        q.includes("edit loop")
      ) {
        return "semantic_loop";
      }
      if (
        q.includes("ignored_constraints") ||
        q.includes("ignored constraints") ||
        q.includes("constraint_violation") ||
        q.includes("constraint violation")
      ) {
        return "ignored_constraints";
      }
      return "";
    },

    isRavenNoiseEvidence(ev, evaluation = this.sessionRavenEval) {
      const key = this.ravenEvidenceMetricKey(ev);
      if (!key || !evaluation) return false;
      const metric = Number(evaluation[key]);
      if (!Number.isFinite(metric)) return false;
      return metric < 0.25;
    },

    ravenDefaultEvidence(evaluation = this.sessionRavenEval) {
      const all = Array.isArray(evaluation?.evidence) ? evaluation.evidence : [];
      if (!all.length) return [];
      const highSignal = all.filter((ev) => !this.isRavenNoiseEvidence(ev, evaluation));
      if (highSignal.length > 0) return highSignal;
      return all.slice(0, 2);
    },

    ravenDisplayedEvidence() {
      const all = Array.isArray(this.sessionRavenEval?.evidence) ? this.sessionRavenEval.evidence : [];
      if (this.sessionRavenShowAllEvidence) return all;
      return this.ravenDefaultEvidence();
    },

    ravenHiddenEvidenceCount() {
      const all = Array.isArray(this.sessionRavenEval?.evidence) ? this.sessionRavenEval.evidence : [];
      if (!all.length) return 0;
      return Math.max(0, all.length - this.ravenDefaultEvidence().length);
    },

    toggleRavenAllEvidence() {
      this.sessionRavenShowAllEvidence = !this.sessionRavenShowAllEvidence;
    },

    isOpenRouterConfigured() {
      return Boolean(this.openrouterSettings && this.openrouterSettings.configured);
    },

    openrouterStatusLabel() {
      const s = this.openrouterSettings;
      if (!s) return this.openrouterError ? "Status unavailable" : "Loading…";
      if (!s.configured) return "Not configured";
      const source = String(s.source || "").toLowerCase();
      if (source === "env" || source === "environment") return "Configured (env)";
      return "Configured (config.toml)";
    },

    openrouterStatusClass() {
      const s = this.openrouterSettings;
      if (!s) return "";
      return s.configured ? "status-ready" : "status-error";
    },

    openrouterKeyPlaceholder() {
      const s = this.openrouterSettings;
      if (s && s.configured && s.masked_key) return "Configured: " + s.masked_key;
      return "sk-or-v1-…";
    },

    applyOpenRouterSettings(data) {
      const src = data && typeof data === "object" ? data : {};
      this.openrouterSettings = src;
      this.openrouterBaseUrl = src.base_url || "https://openrouter.ai/api/v1";
      this.openrouterTrajectoryModel = src.trajectory_model || "langchain/raven-1:free";
      this.openrouterChatModel = src.chat_model || "";
    },

    async loadOpenRouterSettings() {
      this.openrouterLoading = true;
      this.openrouterError = "";
      try {
        const data = await fetchJson("/api/settings/openrouter");
        this.applyOpenRouterSettings(data);
      } catch (err) {
        this.openrouterError = "Could not load OpenRouter settings: " + err.message;
      } finally {
        this.openrouterLoading = false;
      }
    },

    selectOpenRouterTrajectoryModel(model) {
      this.openrouterTrajectoryModel = model;
    },

    async saveOpenRouterSettings() {
      if (this.openrouterSaveBusy) return;
      this.openrouterSaveBusy = true;
      this.openrouterSaveError = "";
      this.openrouterSaveNotice = "";
      try {
        const body = {
          base_url: String(this.openrouterBaseUrl || "").trim() || "https://openrouter.ai/api/v1",
          trajectory_model: String(this.openrouterTrajectoryModel || "").trim() || "langchain/raven-1:free",
          chat_model: String(this.openrouterChatModel || "").trim(),
        };
        const typedKey = String(this.openrouterApiKey || "").trim();
        if (typedKey) body.api_key = typedKey;
        const data = await fetchJson("/api/settings/openrouter", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(body),
        });
        this.applyOpenRouterSettings(data);
        this.openrouterApiKey = "";
        this.openrouterSaveNotice = data && data.configured ? "OpenRouter settings saved." : "Settings saved. Add an API key to enable raven-1 evaluation.";
      } catch (err) {
        this.openrouterSaveError = "Could not save OpenRouter settings: " + err.message;
      } finally {
        this.openrouterSaveBusy = false;
      }
    },

    async clearOpenRouterKey() {
      if (this.openrouterClearBusy) return;
      this.openrouterClearBusy = true;
      this.openrouterSaveError = "";
      this.openrouterSaveNotice = "";
      try {
        const data = await fetchJson("/api/settings/openrouter", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            clear_api_key: true,
            base_url: String(this.openrouterBaseUrl || "").trim() || "https://openrouter.ai/api/v1",
            trajectory_model: String(this.openrouterTrajectoryModel || "").trim() || "langchain/raven-1:free",
            chat_model: String(this.openrouterChatModel || "").trim(),
          }),
        });
        this.applyOpenRouterSettings(data);
        this.openrouterApiKey = "";
        this.openrouterTestResult = null;
        this.openrouterTestError = "";
        this.openrouterSaveNotice = "Saved OpenRouter API key cleared.";
      } catch (err) {
        this.openrouterSaveError = "Could not clear OpenRouter key: " + err.message;
      } finally {
        this.openrouterClearBusy = false;
      }
    },

    async testOpenRouterConnection() {
      if (this.openrouterTestBusy) return;
      this.openrouterTestBusy = true;
      this.openrouterTestError = "";
      this.openrouterTestResult = null;
      try {
        const body = {
          base_url: String(this.openrouterBaseUrl || "").trim() || "https://openrouter.ai/api/v1",
          trajectory_model: String(this.openrouterTrajectoryModel || "").trim() || "langchain/raven-1:free",
        };
        const typedKey = String(this.openrouterApiKey || "").trim();
        if (typedKey) body.api_key = typedKey;
        const data = await fetchJson("/api/settings/openrouter/test", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(body),
        });
        this.openrouterTestResult = data;
        if (!data || data.ok === false) {
          this.openrouterTestError = (data && data.error) || "OpenRouter test failed.";
        }
      } catch (err) {
        this.openrouterTestError = "OpenRouter test failed: " + err.message;
      } finally {
        this.openrouterTestBusy = false;
      }
    },

    openrouterTestCostLabel() {
      const result = this.openrouterTestResult;
      if (!result) return "—";
      const cost = result.cost;
      if (cost === null || cost === undefined || Number(cost) === 0) return "Free";
      return this.fmtUsd(cost);
    },

    sessionsHash({ id = null, source = this.sessionFilter.source, projectId = this.sessionFilter.projectId, quality = this.sessionFilter.quality, from = this.sessionFilter.from, to = this.sessionFilter.to, offset = this.sessionOffset, returnTo = this.sessionReturnHash } = {}) {
      const params = new URLSearchParams();
      if (source) params.set("source", source);
      if (projectId) params.set("project", String(projectId));
      if (quality) params.set("quality", quality);
      if (from) params.set("from", from);
      if (to) params.set("to", to);
      if (offset > 0) params.set("offset", String(offset));
      if (returnTo) params.set("return", returnTo);
      const q = params.toString();
      let hash = "#/sessions";
      if (id) hash += "/" + encodeURIComponent(id);
      if (q) hash += "?" + q;
      return hash;
    },

    navigate(hash) {
      if (location.hash === hash) {
        this.applyRoute();
      } else {
        location.hash = hash;
      }
    },

    async applyRoute() {
      const { segments, params } = parseHash();
      const seg0 = segments[0] || "";
      const source = params.get("source") || "";
      const projectRaw = params.get("project");
      const projectId = projectRaw && /^\d+$/.test(projectRaw) ? Number(projectRaw) : null;
      const idRaw = params.get("id");
      const idNum = idRaw && /^\d+$/.test(idRaw) ? Number(idRaw) : null;
      const quality = params.get("quality") || "";
      const offset = Math.max(0, parseInt(params.get("offset") || "0", 10) || 0);

      let view = "home";
      let activityTab = this.activityTab || "trends";
      let experimentsTab = this.experimentsTab || "benchmarks";
      let settingsTab = this.settingsTab || "sources";
      let insightsSection = this.insightsSection || "insights";
      let projectTab = this.projectTab || "intelligence";
      let selectedProjectId = this.selectedProjectId;
      let id = null;

      if (seg0 === "" || seg0 === "overview" || seg0 === "home") {
        view = "home";
      } else if (seg0 === "projects" || seg0 === "work") {
        view = "projects";
        if (idNum) selectedProjectId = idNum;
        else if (projectId) selectedProjectId = projectId;
        else selectedProjectId = null;
        const tabParam = params.get("tab");
        projectTab = ["intelligence", "handoff", "optimizer", "sessions"].includes(tabParam)
          ? tabParam
          : "intelligence";
        // Set before anything loads, so that it cannot undo what is typed.
        this.applyWorkQuery(params);
      } else if (seg0 === "activity") {
        view = "activity";
        const tabParam = params.get("tab");
        // The old tabs Over time, Kinds of work, and Agents and models are one page now.
        activityTab = ["sessions", "insights"].includes(tabParam) ? tabParam : "trends";
        if (activityTab === "insights") {
          insightsSection = params.get("kind") === "opportunities" ? "opportunities" : "insights";
        }
        if (activityTab === "sessions" && segments[1]) {
          try {
            id = decodeURIComponent(segments[1]);
          } catch {
            id = segments[1];
          }
        }
      } else if (seg0 === "sessions") {
        if (segments[1]) {
          view = "activity";
          activityTab = "sessions";
          try {
            id = decodeURIComponent(segments[1]);
          } catch {
            id = segments[1];
          }
        } else if (params.get("quality")) {
          // Quality links from Doctor still open the filtered session list.
          view = "activity";
          activityTab = "sessions";
        } else {
          // Sessions without a session id are part of Work now.
          view = "projects";
          selectedProjectId = projectId;
          projectTab = projectId ? "sessions" : "intelligence";
          this.applyWorkQuery(params);
        }
      } else if (["workload", "evolution", "timeline", "attribution", "trends"].includes(seg0)) {
        view = "activity";
        activityTab = "trends";
      } else if (seg0 === "insights") {
        view = "activity";
        activityTab = "insights";
        insightsSection = "insights";
      } else if (seg0 === "opportunities") {
        view = "activity";
        activityTab = "insights";
        insightsSection = "opportunities";
      } else if (seg0 === "experiments") {
        view = "experiments";
        const tabParam = params.get("tab");
        // Old links to the library have no tab.
        const library = params.get("studio") || params.get("benchmark");
        experimentsTab = ["benchmarks", "runs", "leaderboard", "environments"].includes(tabParam)
          ? tabParam
          : library
            ? "benchmarks"
            : "runs";
        const studioParam = params.get("studio");
        this.benchTab = ["library", "create", "results"].includes(studioParam) ? studioParam : "library";
      } else if (seg0 === "benchmarks") {
        view = "experiments";
        const tabParam = params.get("tab") || "library";
        if (tabParam === "runs") {
          experimentsTab = "runs";
          this.benchTab = "library";
        } else {
          experimentsTab = "benchmarks";
          this.benchTab = ["library", "create", "results"].includes(tabParam) ? tabParam : "library";
        }
      } else if (seg0 === "arena") {
        view = "experiments";
        experimentsTab = "runs";
        this.benchTab = "library";
      } else if (seg0 === "leaderboard") {
        view = "experiments";
        experimentsTab = "leaderboard";
      } else if (seg0 === "environments") {
        view = "experiments";
        experimentsTab = "environments";
      } else if (seg0 === "optimizer") {
        view = "projects";
        projectTab = "optimizer";
        const optTabParam = params.get("tab");
        this.optimizerTab = ["context", "instructions", "handoffs", "history"].includes(optTabParam)
          ? optTabParam
          : "context";
        if (this.optimizerTab !== "history") {
          const optArtifactParam = params.get("artifact");
          this.optimizerArtifactType = this.optimizerArtifactOptions.some((a) => a.key === optArtifactParam)
            ? optArtifactParam
            : this.defaultArtifactForTab(this.optimizerTab);
        }
        const optProjectRaw = params.get("project_id") || params.get("project");
        selectedProjectId = optProjectRaw && /^\d+$/.test(optProjectRaw)
          ? Number(optProjectRaw)
          : idNum || this.selectedProjectId || null;
        if (!selectedProjectId && this.projects.length) {
          selectedProjectId = this.projects[0].id;
        }
      } else if (seg0 === "search") {
        // Search is part of the Work page.
        view = "projects";
        selectedProjectId = null;
        this.applyWorkQuery(params);
      } else if (seg0 === "doctor") {
        view = "doctor";
      } else if (seg0 === "settings") {
        view = "settings";
        const tabParam = params.get("tab");
        // Old links to the Diagnostics tab now open the Doctor page.
        if (tabParam === "diagnostics") view = "doctor";
        settingsTab = "sources";
      } else if (seg0 === "sources") {
        view = "settings";
        settingsTab = "sources";
      }

      const usesDateRange =
        view === "home" || (view === "activity" && ["trends", "insights"].includes(activityTab));
      // URL date range takes precedence for analytical views; otherwise keep the persisted selection.
      if (usesDateRange && (params.get("range") || params.get("from") || params.get("to"))) {
        const kind = normalizeDateRangeKind(params.get("range") || "custom");
        this.dateRange = {
          kind,
          from: kind === "custom" ? params.get("from") || "" : "",
          to: kind === "custom" ? params.get("to") || "" : "",
        };
        this.persistDateRange();
      }

      this.view = view;
      this.activityTab = activityTab;
      this.experimentsTab = experimentsTab;
      this.settingsTab = settingsTab;
      this.insightsSection = insightsSection;
      this.projectTab = projectTab;
      this.selectedProjectId = selectedProjectId;
      this.sidebarMobileOpen = false;

      if (view === "activity" && activityTab === "sessions") {
        this.sessionReturnHash = params.get("return") || "";
        this.sessionFilter.source = source;
        this.sessionFilter.projectId = projectId;
        this.sessionFilter.quality = quality;
        this.sessionFilter.from = params.get("from") || "";
        this.sessionFilter.to = params.get("to") || "";
        this.sessionOffset = offset;
        this.selectedSessionId = id;
        const key = `${source}|${projectId ?? ""}|${quality}|${this.sessionFilter.from}|${this.sessionFilter.to}|${offset}`;
        const tasks = [];
        if (this.loadedSessionsKey !== key || this.sessionsError) {
          this.loadedSessionsKey = key;
          tasks.push(this.loadSessions(true));
        }
        if (id) {
          tasks.push(this.loadSessionDetail(id));
        } else {
          detailReq++;
          this.selectedSession = null;
          this.sessionDetailError = "";
          this.sessionDetailLoading = false;
          this.resetSessionRavenEval();
        }
        await Promise.all(tasks);
        return;
      }

      this.sessionReturnHash = "";
      this.sessionFilter.source = "";
      this.sessionFilter.projectId = null;
      this.sessionFilter.quality = "";
      this.sessionFilter.from = "";
      this.sessionFilter.to = "";
      this.sessionOffset = 0;
      this.selectedSessionId = null;
      this.selectedSession = null;
      detailReq++;

      if (view === "home") {
        this.updateUrlWithDateRange();
        if (!this.projectsLoaded && !this.projectsLoading) this.loadProjects();
        if (this.overview && !this.overviewLoading && this.overviewKey === this.currentOverviewParams().toString()) {
          await this.$nextTick(() => {
            this.setupChartObserver();
            this.renderCharts();
          });
        } else {
          await this.loadOverview();
        }
        await this.loadHomeData();
        await this.$nextTick(() => {
          this.setupChartObserver();
          this.renderCharts();
        });
      } else if (view === "projects") {
        if (!this.projectsLoaded && !this.projectsLoading) this.loadProjects();
        this.loadWorkFilters();
        if (this.selectedProjectId) {
          if (Number(this.optimizerProjectId) !== Number(this.selectedProjectId)) {
            this.optimizerDetail = null;
            this.optimizerNotice = "";
          }
          this.optimizerProjectId = this.selectedProjectId;
          await this.loadProjectDetailData(this.selectedProjectId);
        } else {
          this.projectIntel = null;
          this.projectIntelError = "";
          this.projectAbandoned = [];
          this.projectAbandonedError = "";
          this.projectHandoff = null;
          this.projectHandoffError = "";
          await this.loadResumeCard();
        }
        if (this.workSearchActive()) this.runSearch();
      } else if (view === "activity") {
        if (activityTab === "trends") {
          this.updateUrlWithDateRange();
          await this.loadTrends();
        } else if (activityTab === "insights") {
          if (insightsSection === "opportunities") {
            this.opportunitySection = params.get("section") || "all";
            const oppProjectRaw = params.get("project_id");
            this.opportunityProjectId = oppProjectRaw && /^\d+$/.test(oppProjectRaw) ? Number(oppProjectRaw) : "";
            this.opportunitySource = params.get("source") || "";
            this.selectedOpportunityId = params.get("id") || null;
            this.updateUrlWithDateRange();
            await this.loadOpportunities();
          } else {
            this.insightCategory = params.get("category") || "all";
            const insightProjectRaw = params.get("project_id") || params.get("project");
            this.insightProjectId = insightProjectRaw && /^\d+$/.test(insightProjectRaw) ? Number(insightProjectRaw) : "";
            this.insightSource = params.get("source") || "";
            const insightRaw = params.get("insight");
            const insightId = insightRaw && /^\d+$/.test(insightRaw) ? Number(insightRaw) : null;
            this.selectedInsightId = insightId;
            this.updateUrlWithDateRange();
            await this.loadInsights();
            if (insightId) {
              const rawTab = params.get("tab");
              const tabParam = ["supporting", "eligible", "comparison", "examples", "methodology"].includes(rawTab)
                ? rawTab
                : "supporting";
              const evFrom = params.get("ev_from");
              const evTo = params.get("ev_to");
              await this.loadInsightDetail(insightId, {
                tab: tabParam,
                from: evFrom === null ? undefined : evFrom,
                to: evTo === null ? undefined : evTo,
              });
            } else {
              insightDetailReq++;
              this.insightDetail = null;
              this.insightDetailError = "";
              this.insightDetailLoading = false;
              this.insightSessions = null;
              this.insightSessionsError = "";
              this.insightSessionsLoading = false;
            }
          }
        }
      } else if (view === "experiments") {
        if (experimentsTab === "benchmarks") {
          const modeParam = params.get("mode");
          this.benchCreateMode = this.benchCreateModeOptions.some((m) => m.key === modeParam) ? modeParam : "python";
          const benchParam = params.get("benchmark");
          this.benchSelectedId = benchParam && /^\d+$/.test(benchParam) ? Number(benchParam) : null;
          const sessionParam = params.get("session");
          if (sessionParam) {
            this.benchTab = "create";
            this.benchCreateMode = "session";
            this.benchCreateSessionId = sessionParam;
          }
          await this.loadBenchmarks();
          const tasks = [];
          if (this.benchSelectedId) tasks.push(this.loadBenchmarkDetail(this.benchSelectedId));
          if (this.benchTab === "create" && this.benchCreateMode === "session") tasks.push(this.loadBenchSessionOptions());
          if (this.benchTab === "results") tasks.push(this.loadArenaRuns());
          const envParam = params.get("env");
          if (envParam && /^\d+$/.test(envParam)) {
            this.benchTab = "create";
            this.benchCreateMode = "description";
            tasks.push(this.prefillBenchmarkFromEnvironment(Number(envParam)));
          }
          await Promise.all(tasks);
          if (this.benchTab === "results" && !this.arenaDetail) {
            const latest = this.latestRunToShow();
            if (latest) await this.loadArenaRun(latest.id);
          }
        } else if (experimentsTab === "runs") {
          const benchParam = params.get("benchmark");
          if (benchParam && /^\d+$/.test(benchParam)) this.benchSelectedId = Number(benchParam);
          await Promise.all([this.loadBenchmarks(), this.loadArenaProviders()]);
          this.syncRunPick();
          this.loadHarnesses();
          const tasks = [this.loadArenaRuns(), this.loadAbRuns(), this.loadArenaModelsPool(), this.loadAbArtifacts(), this.loadExampleRun()];
          if (this.benchSelectedId) tasks.push(this.loadBenchmarkDetail(this.benchSelectedId));
          const arenaRunParam = params.get("arena_run");
          if (arenaRunParam && /^\d+$/.test(arenaRunParam)) tasks.push(this.loadArenaRun(Number(arenaRunParam), true));
          else if (this.arenaActiveRunId) tasks.push(this.loadArenaRun(this.arenaActiveRunId, true));
          const abRunParam = params.get("ab_run");
          if (abRunParam && /^\d+$/.test(abRunParam)) {
            this.runMode = "context";
            tasks.push(this.loadAbRun(Number(abRunParam), true));
          }
          await Promise.all(tasks);
          // Your own latest result.
          if (!this.arenaDetail) {
            const latest = this.latestRunToShow();
            if (latest) await this.loadArenaRun(latest.id);
          }
          this.runPageReady = true;
        } else if (experimentsTab === "leaderboard") {
          const benchParam = params.get("benchmark");
          this.leaderboardBenchmarkId = benchParam && /^\d+$/.test(benchParam) ? benchParam : "";
          const objParam = params.get("objective");
          this.leaderboardObjective = this.leaderboardObjectiveOptions.some((o) => o.key === objParam)
            ? objParam
            : "best_quality";
          const modeParam = params.get("mode");
          this.leaderboardMode = modeParam === "exploratory" ? "exploratory" : "matched";
          await this.loadBenchmarks();
          // Models are ranked on shared tasks, so open one task set: the
          // one you compared models on last.
          if (!this.leaderboardBenchmarkId && benchParam !== "all") {
            await this.loadArenaRuns();
            const id = this.latestRunToShow()?.benchmark_id;
            if (id) this.leaderboardBenchmarkId = String(id);
          }
          await this.loadLeaderboard();
        } else if (experimentsTab === "environments") {
          this.environmentsStatusFilter = params.get("status") || "";
          const projectParam = params.get("project_id") || params.get("project");
          this.environmentsProjectFilter = projectParam && /^\d+$/.test(projectParam) ? Number(projectParam) : null;
          const idParam = params.get("id");
          this.envSelectedId = idParam && /^\d+$/.test(idParam) ? Number(idParam) : null;
          await Promise.all([this.loadEnvironments(), this.loadEnvironmentBackends()]);
          if (this.envSelectedId) await this.openEnvironmentDetail(this.envSelectedId);
        }
      } else if (view === "settings") {
        await this.loadDataQuality();
        await this.loadRemovedProjects();
        const section = params.get("section");
        if (["fireworks", "openrouter"].includes(section)) {
          this.$nextTick(() => document.getElementById(section + "-config")?.scrollIntoView({ block: "start" }));
        }
        if (!this.semanticStatus && !this.semanticLoading) {
          await this.loadSemanticStatus();
        }
        if (!this.openrouterSettings && !this.openrouterLoading) {
          this.loadOpenRouterSettings();
        }
      } else if (view === "doctor") {
        const projectParam = params.get("project_id");
        this.diagnosticsProjectId = projectParam && /^\d+$/.test(projectParam) ? projectParam : "";
        this.doctorShowAll = false;
        await this.loadDoctor(this.diagnosticsProjectId);
      }
    },

    openProjectDetail(id) {
      this.closeMobileSidebar();
      if (!id) {
        this.navigate("#/work");
        return;
      }
      this.clearSearchState();
      this.navigate("#/work?id=" + encodeURIComponent(id));
    },

    closeProjectDetail() {
      this.navigate("#/work");
    },

    setProjectTab(tab) {
      if (!["intelligence", "handoff", "optimizer", "sessions"].includes(tab)) return;
      if (!this.selectedProjectId) return;
      this.projectTab = tab;
      const params = new URLSearchParams();
      params.set("id", String(this.selectedProjectId));
      if (tab !== "intelligence") params.set("tab", tab);
      this.closeMobileSidebar();
      this.navigate("#/work?" + params.toString());
    },

    selectedProject() {
      return (this.projects || []).find((p) => Number(p.id) === Number(this.selectedProjectId)) || null;
    },

    selectedProjectIntel() {
      if (!this.projectIntel) return null;
      return Number(this.projectIntel.project_id) === Number(this.selectedProjectId) ? this.projectIntel : null;
    },

    async loadProjectDetailData(projectId) {
      const id = Number(projectId);
      if (!id) return;
      this.optimizerProjectId = id;
      const tasks = [
        this.loadProjectIntelligence(id),
        this.loadProjectAbandoned(id),
        this.loadProjectSessions(id),
      ];
      if (this.projectTab === "handoff") {
        tasks.push(this.loadProjectHandoff(id, this.handoffBudget));
        tasks.push(this.loadProjectMemory(id));
      }
      if (this.projectTab === "optimizer") tasks.push(this.loadOptimizer());
      await Promise.all(tasks);
    },

    async loadProjectIntelligence(id) {
      const projectId = Number(id);
      if (!projectId) return;
      this.projectIntelLoading = true;
      this.projectIntelError = "";
      if (!this.projectIntel || Number(this.projectIntel.project_id) !== projectId) this.projectIntel = null;
      try {
        const data = await fetchJson("/api/projects/" + projectId + "/intelligence");
        if (Number(this.selectedProjectId) !== projectId) return;
        this.projectIntel = data;
      } catch (err) {
        if (Number(this.selectedProjectId) !== projectId) return;
        this.projectIntelError = "Could not load project intelligence: " + err.message;
      } finally {
        if (Number(this.selectedProjectId) === projectId) this.projectIntelLoading = false;
      }
    },

    async loadProjectAbandoned(id) {
      const projectId = Number(id);
      if (!projectId) return;
      this.projectAbandonedLoading = true;
      this.projectAbandonedError = "";
      if (this.projectAbandonedFor !== projectId) this.projectAbandoned = [];
      this.projectAbandonedFor = projectId;
      try {
        const rows = await fetchJson("/api/abandoned-work?project_id=" + encodeURIComponent(projectId));
        if (Number(this.selectedProjectId) !== projectId) return;
        this.projectAbandoned = Array.isArray(rows) ? rows : [];
      } catch (err) {
        if (Number(this.selectedProjectId) !== projectId) return;
        this.projectAbandoned = [];
        this.projectAbandonedError = "Could not load unresolved work: " + err.message;
      } finally {
        if (Number(this.selectedProjectId) === projectId) this.projectAbandonedLoading = false;
      }
    },

    async loadProjectSessions(id) {
      const projectId = Number(id);
      if (!projectId) return;
      this.projectSessionsLoading = true;
      this.projectSessionsError = "";
      if (this.projectSessionsFor !== projectId) this.projectSessions = [];
      this.projectSessionsFor = projectId;
      try {
        const rows = await fetchJson("/api/sessions?project_id=" + encodeURIComponent(projectId) + "&limit=50");
        if (Number(this.selectedProjectId) !== projectId) return;
        this.projectSessions = Array.isArray(rows) ? rows : [];
      } catch (err) {
        if (Number(this.selectedProjectId) !== projectId) return;
        this.projectSessions = [];
        this.projectSessionsError = "Could not load project sessions: " + err.message;
      } finally {
        if (Number(this.selectedProjectId) === projectId) this.projectSessionsLoading = false;
      }
    },

    async loadProjectHandoff(projectId, budget = this.handoffBudget) {
      const id = Number(projectId);
      if (!id) return;
      this.projectHandoffLoading = true;
      this.projectHandoffError = "";
      this.handoffCopied = false;
      if (this.projectHandoff && Number(this.projectHandoff.project_id) !== id) {
        this.projectHandoff = null;
      }
      const task = String(this.handoffTask || "").trim();
      const endpoint = "/api/projects/" + id + "/context-handoff";
      const payload = { budget: budget || "standard" };
      if (task) payload.task = task;
      try {
        const data = await fetchJson(endpoint, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(payload),
        });
        if (Number(this.selectedProjectId) !== id) return;
        this.projectHandoff = data;
        if (data?.budget && ["compact", "standard", "detailed"].includes(data.budget)) {
          this.handoffBudget = data.budget;
        }
      } catch (err) {
        if (Number(this.selectedProjectId) !== id) return;
        this.projectHandoff = null;
        this.projectHandoffError = "Could not generate handoff: " + err.message;
      } finally {
        if (Number(this.selectedProjectId) === id) this.projectHandoffLoading = false;
      }
    },

    async loadProjectMemory(projectId) {
      const id = Number(projectId);
      if (!id) return;
      this.projectMemoryLoading = true;
      this.projectMemoryError = "";
      try {
        const data = await fetchJson("/api/projects/" + id + "/memory");
        if (Number(this.selectedProjectId) !== id) return;
        this.projectMemory = Array.isArray(data?.records) ? data.records : [];
      } catch (err) {
        if (Number(this.selectedProjectId) !== id) return;
        this.projectMemory = [];
        this.projectMemoryError = "Could not load project memory: " + err.message;
      } finally {
        if (Number(this.selectedProjectId) === id) this.projectMemoryLoading = false;
      }
    },

    async confirmProjectMemory(memoryId, state) {
      const id = Number(this.selectedProjectId);
      if (!id || !memoryId) return;
      try {
        await fetchJson(
          "/api/projects/" + id + "/memory/" + encodeURIComponent(memoryId) + "/confirm",
          {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ state }),
          }
        );
        await this.loadProjectMemory(id);
        this.setToast(
          state === "confirmed"
            ? "Project memory confirmed."
            : state === "rejected"
              ? "Project memory rejected."
              : "Project memory reset."
        );
      } catch (err) {
        this.setToast("Could not update project memory: " + err.message, true);
      }
    },

    memoryFreshnessClass(state) {
      const s = String(state || "").toLowerCase();
      if (s === "confirmed") return "status-passed";
      if (s === "rejected" || s === "superseded") return "status-failed";
      if (s === "stale" || s === "uncertain") return "status-draft";
      return "status-candidate";
    },

    setHandoffBudget(budget) {
      if (!["compact", "standard", "detailed"].includes(budget)) return;
      this.handoffBudget = budget;
      this.handoffCopied = false;
      if (this.selectedProjectId) this.loadProjectHandoff(this.selectedProjectId, budget);
    },

    async copyHandoffMarkdown() {
      const text = this.projectHandoff?.markdown || "";
      if (!text) return;
      const ok = await this.copyText(text);
      if (ok) {
        this.handoffCopied = true;
        if (handoffCopiedTimer) clearTimeout(handoffCopiedTimer);
        handoffCopiedTimer = setTimeout(() => {
          this.handoffCopied = false;
        }, 2000);
      } else {
        this.setToast("Clipboard unavailable. Select and copy the handoff preview text.", true);
      }
    },

    copyText(text) {
      if (!text) return Promise.resolve(false);
      try {
        if (navigator.clipboard && navigator.clipboard.writeText) {
          return navigator.clipboard.writeText(text).then(
            () => true,
            () => this.fallbackCopyText(text)
          );
        }
      } catch {}
      return Promise.resolve(this.fallbackCopyText(text));
    },

    fallbackCopyText(text) {
      try {
        const ta = document.createElement("textarea");
        ta.value = text;
        ta.setAttribute("readonly", "");
        ta.style.position = "fixed";
        ta.style.top = "-1000px";
        ta.style.opacity = "0";
        document.body.appendChild(ta);
        ta.select();
        const ok = document.execCommand("copy");
        document.body.removeChild(ta);
        return ok;
      } catch {
        return false;
      }
    },

    openProjectSession(sessionId) {
      if (!sessionId) return;
      const params = new URLSearchParams();
      if (this.selectedProjectId) {
        params.set("return", "#/work?id=" + encodeURIComponent(this.selectedProjectId) + "&tab=sessions");
      }
      this.closeMobileSidebar();
      this.navigate("#/sessions/" + encodeURIComponent(sessionId) + (params.toString() ? "?" + params.toString() : ""));
    },

    projectLastActive(project) {
      return project?.last_active || project?.last_session_at || project?.last_active_at || project?.last_activity || "";
    },

    projectActivityMs(project) {
      const parsed = parseDate(this.projectLastActive(project));
      return parsed ? parsed.getTime() : 0;
    },

    // Home summary tiles, accounting items and table rows open a detail drawer.
    // Each drawer explains one number from the overview and links to the page
    // where the underlying records live.
    openHomeDetail(key) {
      this.homeDetailKey = key;
      this.homeDetailSessions = [];
      this.homeDetailSessionsError = "";
      this.homeDetailSessionsLoading = false;
      if (this.homeDetailNeedsSessions(key)) this.loadHomeDetailSessions();
    },

    closeHomeDetail() {
      homeDetailReq++;
      this.homeDetailKey = "";
      this.homeDetailSessions = [];
      this.homeDetailSessionsLoading = false;
      this.homeDetailSessionsError = "";
    },

    homeDetailNeedsSessions(key) {
      return ["sessions", "corrections", "tool-errors", "zero-token"].includes(String(key || ""));
    },

    async loadHomeDetailSessions() {
      const key = this.homeDetailKey;
      if (!this.homeDetailNeedsSessions(key)) return;
      const token = ++homeDetailReq;
      this.homeDetailSessionsLoading = true;
      this.homeDetailSessionsError = "";
      const params = new URLSearchParams({ limit: "10", offset: "0" });
      if (this.overview?.range_from) params.set("from", this.overview.range_from);
      if (this.overview?.range_to) params.set("to", this.overview.range_to);
      if (key === "zero-token") params.set("quality", "zero_tokens");
      if (key === "corrections") params.set("sort", "corrections");
      if (key === "tool-errors") params.set("sort", "errors");
      try {
        const data = await fetchJson("/api/sessions?" + params.toString());
        if (token !== homeDetailReq || key !== this.homeDetailKey) return;
        this.homeDetailSessions = Array.isArray(data) ? data : [];
      } catch (err) {
        if (token !== homeDetailReq) return;
        this.homeDetailSessions = [];
        this.homeDetailSessionsError = "Could not load sessions: " + err.message;
      } finally {
        if (token === homeDetailReq) this.homeDetailSessionsLoading = false;
      }
    },

    homeDetailTitle() {
      const key = String(this.homeDetailKey || "");
      if (key.startsWith("model:")) return key.slice(6);
      if (key.startsWith("tool:")) return key.slice(5);
      const titles = {
        sessions: "Sessions in scope",
        projects: "Projects in scope",
        tokens: "Tokens (in + out)",
        cost: "Est. API-equiv cost",
        "tool-calls": "Tool calls",
        corrections: "Correction signals",
        "tool-errors": "Tool errors",
        "input-tokens": "Input tokens",
        "output-tokens": "Output tokens",
        "cache-reads": "Cache reads",
        "cache-writes": "Cache writes",
        "token-sessions": "Sessions with recorded tokens",
        pricing: "Pricing model",
        "unknown-models": "Unknown-model tokens",
        "zero-token": "Zero-token sessions",
      };
      return titles[key] || "Home detail";
    },

    homeDetailEyebrow() {
      const key = String(this.homeDetailKey || "");
      if (key.startsWith("model:")) return "Model";
      if (key.startsWith("tool:")) return "Tool";
      if (
        [
          "input-tokens",
          "output-tokens",
          "cache-reads",
          "cache-writes",
          "token-sessions",
          "pricing",
          "unknown-models",
          "zero-token",
        ].includes(key)
      ) {
        return "Usage accounting";
      }
      if (["tool-calls", "corrections", "tool-errors"].includes(key)) return "Activity signals";
      return "Home";
    },

    homeDetailScope() {
      const resolved = this.dateRangeResolved();
      const period =
        resolved.kind === "all"
          ? "All time"
          : `${this.dateRangeLabel()} (${resolved.from || "…"} → ${resolved.to || "…"} UTC)`;
      return "Scope: " + period;
    },

    homeDetailBillableTokens() {
      const o = this.overview;
      if (!o) return 0;
      return (
        Number(o.total_input_tokens || 0) +
        Number(o.total_output_tokens || 0) +
        Number(o.total_cache_read_tokens || 0) +
        Number(o.total_cache_write_tokens || 0)
      );
    },

    homeDetailModelRows(metric) {
      const models = (this.overview?.top_models || []).slice();
      const value = (m) => {
        if (metric === "cost") return Number(m.estimated_cost_usd || 0);
        if (metric === "input_tokens") return Number(m.input_tokens || 0);
        if (metric === "output_tokens") return Number(m.output_tokens || 0);
        if (metric === "cache_read_tokens") return Number(m.cache_read_tokens || 0);
        if (metric === "cache_write_tokens") return Number(m.cache_write_tokens || 0);
        if (metric === "cache_tokens") {
          return Number(m.cache_read_tokens || 0) + Number(m.cache_write_tokens || 0);
        }
        if (metric === "sessions") return Number(m.sessions || 0);
        if (metric === "turns") return Number(m.turns || 0);
        return Number(m.input_tokens || 0) + Number(m.output_tokens || 0);
      };
      const total = models.reduce((sum, m) => sum + value(m), 0);
      const max = models.reduce((top, m) => Math.max(top, value(m)), 0);
      return models
        .map((m) => {
          const v = value(m);
          return {
            ...m,
            detailValue: v,
            share: total > 0 ? (v / total) * 100 : 0,
            barPct: max > 0 ? Math.max(2, Math.round((v / max) * 100)) : 0,
          };
        })
        .sort((a, b) => b.detailValue - a.detailValue || String(a.model).localeCompare(String(b.model)));
    },

    homeDetailProjectRows(metric) {
      const projects = (this.overview?.top_projects || []).slice();
      const value = (p) => {
        if (metric === "sessions") return Number(p.sessions || 0);
        if (metric === "cost") return Number(p.estimated_cost_usd || 0);
        if (metric === "corrections") return Number(p.corrections || 0);
        if (metric === "errors") return Number(p.errors || 0);
        return Number(p.total_tokens || 0);
      };
      const max = projects.reduce((top, p) => Math.max(top, value(p)), 0);
      return projects
        .map((p) => {
          const v = value(p);
          return {
            ...p,
            detailValue: v,
            barPct: max > 0 ? Math.max(2, Math.round((v / max) * 100)) : 0,
          };
        })
        .sort((a, b) => b.detailValue - a.detailValue || String(a.name).localeCompare(String(b.name)));
    },

    homeDetailToolRows(sortBy = "calls") {
      const tools = (this.overview?.top_tools || []).slice();
      const value = sortBy === "errors" ? (t) => Number(t.errors || 0) : (t) => Number(t.calls || 0);
      const max = tools.reduce((top, t) => Math.max(top, value(t)), 0);
      return tools
        .map((t) => {
          const calls = Number(t.calls || 0);
          const errors = Number(t.errors || 0);
          return {
            ...t,
            detailValue: value(t),
            errorRate: calls > 0 ? (errors / calls) * 100 : 0,
            barPct: max > 0 ? Math.max(2, Math.round((value(t) / max) * 100)) : 0,
          };
        })
        .sort(
          (a, b) =>
            b.detailValue - a.detailValue ||
            b.calls - a.calls ||
            String(a.tool_name).localeCompare(String(b.tool_name))
        );
    },

    homeDetailUnpricedModels() {
      return (this.overview?.top_models || [])
        .filter(
          (m) =>
            m.pricing_status === "includes_unknown_model" ||
            /unknown/i.test(String(m.model || ""))
        )
        .map((m) => ({
          ...m,
          billable:
            Number(m.input_tokens || 0) +
            Number(m.output_tokens || 0) +
            Number(m.cache_read_tokens || 0) +
            Number(m.cache_write_tokens || 0),
        }))
        .sort((a, b) => b.billable - a.billable || String(a.model).localeCompare(String(b.model)));
    },

    homeDetailTool() {
      const key = String(this.homeDetailKey || "");
      if (!key.startsWith("tool:")) return null;
      const name = key.slice(5);
      const tool = (this.overview?.top_tools || []).find((t) => t.tool_name === name);
      if (!tool) return null;
      const calls = Number(tool.calls || 0);
      const errors = Number(tool.errors || 0);
      const totalCalls = (this.overview?.top_tools || []).reduce(
        (sum, t) => sum + Number(t.calls || 0),
        0
      );
      return {
        ...tool,
        errorRate: calls > 0 ? (errors / calls) * 100 : 0,
        shareOfTopActions: totalCalls > 0 ? (calls / totalCalls) * 100 : 0,
      };
    },

    homeDetailModel() {
      const key = String(this.homeDetailKey || "");
      if (!key.startsWith("model:")) return null;
      const name = key.slice(6);
      const model = (this.overview?.top_models || []).find((m) => m.model === name);
      if (!model) return null;
      const tokenTotal = (this.overview?.top_models || []).reduce(
        (sum, m) => sum + Number(m.input_tokens || 0) + Number(m.output_tokens || 0),
        0
      );
      const tokens = Number(model.input_tokens || 0) + Number(model.output_tokens || 0);
      return {
        ...model,
        tokens,
        cacheTokens: Number(model.cache_read_tokens || 0) + Number(model.cache_write_tokens || 0),
        tokenShare: tokenTotal > 0 ? (tokens / tokenTotal) * 100 : 0,
        costShare:
          Number(this.overview?.estimated_cost_usd || 0) > 0
            ? (Number(model.estimated_cost_usd || 0) / Number(this.overview.estimated_cost_usd)) * 100
            : 0,
      };
    },

    homeDetailTokenAccounting() {
      const map = {
        "input-tokens": {
          label: "Input tokens",
          field: "total_input_tokens",
          metric: "input_tokens",
          note: "Recorded input tokens from model usage rows for the selected period.",
        },
        "output-tokens": {
          label: "Output tokens",
          field: "total_output_tokens",
          metric: "output_tokens",
          note: "Recorded output tokens from model usage rows for the selected period.",
        },
        "cache-reads": {
          label: "Cache reads",
          field: "total_cache_read_tokens",
          metric: "cache_read_tokens",
          note: "Prompt-cache reads, recorded separately from input and output tokens and priced at the cache-read rate.",
        },
        "cache-writes": {
          label: "Cache writes",
          field: "total_cache_write_tokens",
          metric: "cache_write_tokens",
          note: "Prompt-cache writes, recorded separately from input and output tokens and priced at the cache-write rate.",
        },
      };
      const cfg = map[this.homeDetailKey];
      if (!cfg) return null;
      return {
        ...cfg,
        total: Number(this.overview?.[cfg.field] || 0),
        billable: this.homeDetailBillableTokens(),
        rows: this.homeDetailModelRows(cfg.metric),
      };
    },

    homeDetailPct(part, total) {
      const t = Number(total || 0);
      if (!t) return "0%";
      return ((Number(part || 0) / t) * 100).toFixed(1) + "%";
    },

    homeDetailShareWidth(part, total) {
      const t = Number(total || 0);
      if (!t) return "0%";
      return Math.max(0, Math.min(100, (Number(part || 0) / t) * 100)).toFixed(1) + "%";
    },

    homeDetailAvg(total, sessions) {
      const n = Number(sessions || 0);
      if (!n) return 0;
      return Number(total || 0) / n;
    },

    openSessionsFromHome(opts = {}) {
      const from = opts.from !== undefined ? opts.from : this.overview?.range_from || "";
      const to = opts.to !== undefined ? opts.to : this.overview?.range_to || "";
      const quality = opts.quality || "";
      this.closeHomeDetail();
      this.navigate(
        this.sessionsHash({
          id: null,
          source: "",
          projectId: null,
          quality,
          from,
          to,
          offset: 0,
        })
      );
    },

    openActivityFromHome(tab) {
      this.closeHomeDetail();
      const params = dateRangeParamsFromState(this.dateRange);
      if (tab && tab !== "timeline") params.set("tab", tab);
      this.navigate("#/activity?" + params.toString());
    },

    openSettingsFromHome() {
      this.closeHomeDetail();
      this.navigate("#/settings");
    },

    openDoctorFromHome() {
      this.closeHomeDetail();
      this.navigate("#/doctor");
    },

    openProjectsFromHome() {
      this.closeHomeDetail();
      this.navigate("#/projects");
    },

    openProjectFromHome(id) {
      this.closeHomeDetail();
      this.openProjectDetail(id);
    },

    jumpFromHomeToSession(id) {
      if (!id) return;
      this.closeHomeDetail();
      this.jumpToSession(id);
    },

    homeProject() {
      const kind = normalizeDateRangeKind(this.dateRange?.kind);
      const filtered = kind !== "all";
      let candidates = this.projects || [];
      if (filtered && this.overview && Array.isArray(this.overview.top_projects)) {
        const byId = new Map(candidates.map((p) => [String(p.id), p]));
        candidates = this.overview.top_projects.map((tp) => {
          const existing = byId.get(String(tp.id)) || {};
          return {
            ...existing,
            ...tp,
            last_active: tp.last_active || existing.last_active || "",
          };
        });
      }
      if (!candidates.length) return null;
      return candidates.slice().sort((a, b) => {
        const diff = this.projectActivityMs(b) - this.projectActivityMs(a);
        if (diff !== 0) return diff;
        return String(a.name || "").localeCompare(String(b.name || ""));
      })[0] || null;
    },

    async loadHomeData() {
      if (!this.projectsLoaded && !this.projectsLoading) await this.loadProjects();
    },

    async loadResumeCard() {
      if (!this.projectsLoaded && !this.projectsLoading) await this.loadProjects();
      const project = this.homeProject();
      if (project) await this.loadHomeIntelligence(project.id);
    },

    async loadHomeRemediation(projectId = this.diagnosticsProjectId) {
      this.homeRemediationLoading = true;
      try {
        const params = new URLSearchParams({ limit: "100" });
        if (projectId) params.set("project_id", String(projectId));
        const data = await this.cachedApiJson("/api/remediation", params, () => this.loadDoctor());
        const rows = Array.isArray(data?.recommendations) ? data.recommendations : [];
        this.homeRemediation = rows.filter((r) => r && r.state !== "dismissed");
      } catch {
        this.homeRemediation = [];
      } finally {
        this.homeRemediationLoading = false;
      }
    },

    async dismissHomeRemediation(rec) {
      if (!rec?.recommendation_id || this.homeRemediationBusy) return;
      this.homeRemediationBusy = true;
      try {
        await fetchJson(
          "/api/remediation/" + encodeURIComponent(rec.recommendation_id) + "/state",
          {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ state: "dismissed" }),
          }
        );
        this.setToast("Problem dismissed.");
        await this.loadDoctor();
      } catch (err) {
        this.setToast("Could not dismiss this problem: " + err.message, true);
      } finally {
        this.homeRemediationBusy = false;
      }
    },

    async loadHomeIntelligence(projectId) {
      const id = Number(projectId);
      if (!id) return;
      this.homeIntelLoading = true;
      this.homeIntelError = "";
      if (this.homeIntelProjectId !== id) this.homeIntel = null;
      try {
        const data = await fetchJson("/api/projects/" + id + "/intelligence");
        this.homeIntel = data;
        this.homeIntelProjectId = id;
      } catch (err) {
        this.homeIntel = null;
        this.homeIntelError = "Could not load project intelligence: " + err.message;
      } finally {
        this.homeIntelLoading = false;
      }
    },

    async resumeHomeProject() {
      const project = this.homeProject();
      if (!project || this.homeHandoffBusy) return;
      this.homeHandoffBusy = true;
      try {
        const handoff = await fetchJson("/api/projects/" + project.id + "/context-handoff", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ budget: "standard" }),
        });
        this.projectHandoff = handoff;
        this.handoffBudget = handoff?.budget || "standard";
        const ok = await this.copyText(handoff?.markdown || "");
        this.handoffCopied = ok;
        if (ok) {
          this.setToast("Handoff copied to clipboard.");
          if (handoffCopiedTimer) clearTimeout(handoffCopiedTimer);
          handoffCopiedTimer = setTimeout(() => {
            this.handoffCopied = false;
          }, 2000);
        } else {
          this.setToast("Clipboard unavailable. Opening the handoff so you can copy it.", true);
          this.navigate("#/projects?id=" + encodeURIComponent(project.id) + "&tab=handoff");
        }
      } catch (err) {
        this.setToast("Could not generate handoff: " + err.message, true);
      } finally {
        this.homeHandoffBusy = false;
      }
    },

    openHomeHandoff() {
      const project = this.homeProject();
      if (!project) return;
      this.closeMobileSidebar();
      this.navigate("#/projects?id=" + encodeURIComponent(project.id) + "&tab=handoff");
    },

    openHomeLastSession() {
      const id = this.homeIntel?.last_session_id;
      if (id) this.jumpToSession(id);
    },

    async loadDiagnostics(projectId = this.diagnosticsProjectId) {
      this.diagnosticsLoading = true;
      this.diagnosticsError = "";
      const pid = projectId && /^\d+$/.test(String(projectId)) ? String(projectId) : "";
      this.diagnosticsProjectId = pid;
      const params = new URLSearchParams();
      if (pid) params.set("project_id", pid);
      try {
        this.diagnosticsReport = await this.cachedApiJson("/api/diagnostics", params, () => this.loadDoctor());
      } catch (err) {
        this.diagnosticsReport = null;
        this.diagnosticsError = "Could not load diagnostics: " + err.message;
      } finally {
        this.diagnosticsLoading = false;
      }
    },

    diagnosticKey(diag) {
      if (!diag) return "";
      return String(diag.id || diag.category + ":" + diag.title);
    },

    setDiagnosticsProjectFilter() {
      const params = new URLSearchParams();
      if (this.diagnosticsProjectId) params.set("project_id", String(this.diagnosticsProjectId));
      const q = params.toString();
      this.navigate("#/doctor" + (q ? "?" + q : ""));
    },

    displayModel(model) {
      const value = String(model || "");
      const prefix = "accounts/fireworks/models/";
      return value.startsWith(prefix) ? value.slice(prefix.length) : value;
    },

    recentExperimentRows() {
      const rows = [];
      for (const r of this.arenaRuns || []) {
        rows.push({
          key: "arena-" + r.id,
          kind: "arena",
          id: r.id,
          kindLabel: "Arena",
          title: "Run #" + r.id + (r.benchmark_id ? " · benchmark #" + r.benchmark_id : ""),
          status: r.status || "unknown",
          statusLabel: r.status || "unknown",
          evaluatedLabel: this.fmtNum(r.completed_requests || 0) + "/" + this.fmtNum(r.total_requests || 0) + " evaluated",
          models: r.models || [],
          cost: Number(r.estimated_cost_usd || 0),
          created_at: r.created_at || "",
        });
      }
      for (const r of this.abRuns || []) {
        let evaluatedLabel = Math.round(Number(r.baseline_evaluation_coverage || 0) * 100) + "% evaluated";
        if (this.abDetail && Number(this.abDetail.id) === Number(r.id)) {
          const totalTasks = (this.abDetail.tasks || []).length;
          evaluatedLabel = this.fmtNum(this.abDetail.matched_evaluated_tasks || 0) + "/" + this.fmtNum(totalTasks) + " evaluated";
        }
        rows.push({
          key: "ab-" + r.id,
          kind: "ab",
          id: r.id,
          kindLabel: "Context A/B",
          title: "A/B #" + r.id + (r.artifact_title ? " · " + r.artifact_title : ""),
          status: r.status || "unknown",
          statusLabel: r.status || "unknown",
          evaluatedLabel,
          models: r.models || [],
          cost: Number(r.baseline_cost_usd || 0) + Number(r.optimized_cost_usd || 0),
          created_at: r.created_at || "",
        });
      }
      rows.sort((a, b) => String(b.created_at || "").localeCompare(String(a.created_at || "")));
      return rows.slice(0, 6);
    },

    openExperimentRow(row) {
      if (!row) return;
      this.openExperimentRun(row.kind, row.id);
    },

    openExperimentRun(kind, id) {
      if (!id) return;
      this.closeMobileSidebar();
      const params = new URLSearchParams({ tab: "runs" });
      if (kind === "arena") params.set("arena_run", String(id));
      else params.set("ab_run", String(id));
      this.navigate("#/experiments?" + params.toString());
    },

    abIntegrity(detail) {
      const i = detail?.integrity || {};
      const quality =
        i.quality_comparison_valid !== undefined
          ? Boolean(i.quality_comparison_valid)
          : Boolean(detail?.quality_comparison_valid);
      return {
        executed: Boolean(i.executed),
        comparable: Boolean(i.comparable),
        informative: Boolean(i.informative),
        replicated: Boolean(i.replicated),
        quality_comparison_valid: quality,
        cost_comparison_valid: Boolean(i.cost_comparison_valid ?? detail?.cost_comparison_valid),
      };
    },

    abIsInconclusive(detail) {
      if (!detail) return false;
      const integrity = this.abIntegrity(detail);
      return detail.comparison_conclusive === false || integrity.quality_comparison_valid === false;
    },

    abCaveats(detail) {
      return Array.isArray(detail?.evaluation_caveats) ? detail.evaluation_caveats : [];
    },

    abTruncationCount(detail, side = "baseline") {
      const models = Array.isArray(detail?.models) ? detail.models : [];
      const key = side === "optimized" ? "optimized_truncation_count" : "baseline_truncation_count";
      return models.reduce((sum, m) => sum + Number(m?.[key] || 0), 0);
    },

    abContextOverhead(detail) {
      const models = Array.isArray(detail?.models) ? detail.models : [];
      return models.reduce((sum, m) => sum + Number(m?.context_overhead_input_tokens || 0), 0);
    },

    benchmarkCapabilityInfo(item) {
      const benchmark = item?.benchmark ? item.benchmark : item;
      const hidden = item?.hidden_tests || [];
      const verificationTypes = hidden.map((h) => String(h.verification_type || ""));
      const split = splitBenchmarkDescription(benchmark?.description);
      const manifest = split?.manifest || {};
      const metaText = [
        benchmark?.name,
        benchmark?.description,
        benchmark?.origin,
        benchmark?.language,
        benchmark?.capability_kind,
        benchmark?.capability_type,
        benchmark?.suite_kind,
        manifest?.capability_kind,
        manifest?.capability_type,
        manifest?.suite_kind,
        manifest?.kind,
      ]
        .filter(Boolean)
        .join(" ")
        .toLowerCase();
      const hasPythonExecTask = verificationTypes.some((t) => /python|py_exec|exec_python/i.test(t));
      const hasPatchTask =
        verificationTypes.some((t) => /git_patch_test/i.test(t));
      if (/capability_executable|python_exec|executable python|python executable/.test(metaText) || hasPythonExecTask) {
        return {
          label: "Runs Python tests",
          shortLabel: "Executable Python",
          code: "capability_executable",
          cls: "capability-executable",
        };
      }
      if (hasPatchTask || /git_patch_test|executable patch/.test(metaText)) {
        return {
          label: "Runs your project tests",
          shortLabel: "Executable Patch",
          code: "capability_executable",
          cls: "capability-executable",
        };
      }
      if (benchmark?.has_executable_tasks) {
        return { label: "Runs real tests", shortLabel: "Runs real tests", code: "capability_executable", cls: "capability-executable" };
      }
      return {
        label: "Compares the answer",
        shortLabel: "Structured JSON",
        code: "capability_structured",
        cls: "capability-structured",
      };
    },

    taskCapabilityInfo(task) {
      const hidden = this.taskHiddenTest(task);
      const type = String(hidden?.verification_type || "").toLowerCase();
      if (/python|py_exec|exec_python/.test(type)) {
        return { label: "Runs Python tests", code: "capability_executable", cls: "capability-executable" };
      }
      if (type === "git_patch_test") {
        return { label: "Runs your project tests", code: "capability_executable", cls: "capability-executable" };
      }
      return { label: "Compares the answer", code: "capability_structured", cls: "capability-structured" };
    },

    async generatePythonExecSuite() {
      if (this.pythonExecBusy) return;
      this.pythonExecBusy = true;
      this.pythonExecError = "";
      this.pythonExecNotice = "";
      try {
        const body = { verify_now: true };
        body.name = String(this.pythonExecName || "").trim() || "Python coding tests";
        const detail = await fetchJson("/api/benchmarks/generate-python-exec", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(body),
        });
        const newId = detail?.benchmark?.id;
        const notice = "Generated executable Python suite with " + pluralize((detail?.tasks || []).length, "task") + ".";
        await this.loadBenchmarks();
        if (newId) {
          this.experimentsTab = "benchmarks";
          this.benchTab = "library";
          await this.loadBenchmarkDetail(newId);
          if (history.replaceState) {
            history.replaceState(null, "", this.benchHash({ tab: "library", benchmark: newId }));
          }
        }
        this.pythonExecNotice = notice;
        this.pythonExecName = "";
      } catch (err) {
        this.pythonExecError = "Could not generate executable Python suite: " + err.message;
      } finally {
        this.pythonExecBusy = false;
      }
    },

    setActivityTab(tab) {
      if (!["trends", "sessions", "insights"].includes(tab)) return;
      this.activityTab = tab;
      const params = new URLSearchParams();
      if (tab !== "trends") params.set("tab", tab);
      if (tab === "insights" && this.insightsSection === "opportunities") params.set("kind", "opportunities");
      const q = params.toString();
      this.closeMobileSidebar();
      this.navigate("#/activity" + (q ? "?" + q : ""));
    },

    setInsightsSection(section) {
      if (!["insights", "opportunities"].includes(section)) return;
      this.insightsSection = section;
      const params = new URLSearchParams();
      params.set("tab", "insights");
      const range = dateRangeParamsFromState(this.dateRange);
      for (const [k, v] of range.entries()) params.set(k, v);
      if (section === "opportunities") {
        params.set("kind", "opportunities");
        if (this.opportunityProjectId) params.set("project_id", String(this.opportunityProjectId));
        if (this.opportunitySource) params.set("source", this.opportunitySource);
        if (this.opportunitySection && this.opportunitySection !== "all") params.set("section", this.opportunitySection);
        if (this.selectedOpportunityId) params.set("id", this.selectedOpportunityId);
      } else {
        if (this.insightCategory && this.insightCategory !== "all") params.set("category", this.insightCategory);
        if (this.insightProjectId) params.set("project_id", String(this.insightProjectId));
        if (this.insightSource) params.set("source", this.insightSource);
        if (this.selectedInsightId) params.set("insight", String(this.selectedInsightId));
      }
      this.navigate("#/activity?" + params.toString());
    },

    setExperimentsTab(tab) {
      if (!["benchmarks", "runs", "leaderboard", "environments"].includes(tab)) return;
      this.experimentsTab = tab;
      if (tab === "benchmarks" && !["library", "create", "results"].includes(this.benchTab)) {
        this.benchTab = "library";
      }
      const params = new URLSearchParams();
      params.set("tab", tab);
      if (tab === "benchmarks" && this.benchTab && this.benchTab !== "library") params.set("studio", this.benchTab);
      if ((tab === "runs" || tab === "benchmarks") && this.benchSelectedId) {
        params.set("benchmark", String(this.benchSelectedId));
      }
      const q = params.toString();
      this.closeMobileSidebar();
      this.navigate("#/experiments" + (q ? "?" + q : ""));
    },

    setSettingsTab(tab) {
      if (!["sources", "diagnostics"].includes(tab)) return;
      this.settingsTab = "sources";
      this.closeMobileSidebar();
      if (tab === "diagnostics") {
        this.navigate("#/doctor");
        return;
      }
      this.loadOpenRouterSettings();
      this.loadRemovedProjects();
      this.navigate("#/settings");
    },

    selectSession(id) {
      if (this.selectedSessionId === id) return;
      this.navigate(this.sessionsHash({ id }));
    },

    selectAdjacentSession(delta) {
      const rows = this.sessionRows().map((row) => row.s);
      if (!rows.length) return;
      const current = rows.findIndex((s) => s.id === this.selectedSessionId);
      let next;
      if (current === -1) next = delta > 0 ? 0 : rows.length - 1;
      else next = Math.min(rows.length - 1, Math.max(0, current + delta));
      if (next !== current) this.selectSession(rows[next].id);
    },

    backToSessionList() {
      this.navigate("#/work");
    },

    prevPage() {
      if (this.sessionOffset <= 0) return;
      const offset = Math.max(0, this.sessionOffset - this.sessionLimit);
      this.navigate(this.sessionsHash({ id: null, offset }));
    },

    nextPage() {
      if (!this.hasMore) return;
      const offset = this.sessionOffset + this.sessionLimit;
      this.navigate(this.sessionsHash({ id: null, offset }));
    },

    onSourceFilterChange() {
      this.navigate(this.sessionsHash({ id: null, source: this.sessionFilter.source, projectId: this.sessionFilter.projectId, quality: this.sessionFilter.quality, from: this.sessionFilter.from, to: this.sessionFilter.to, offset: 0 }));
    },

    onSessionDateFilterChange() {
      this.navigate(this.sessionsHash({ id: null, from: this.sessionFilter.from, to: this.sessionFilter.to, offset: 0 }));
    },

    clearSessionDateFilter() {
      this.sessionFilter.from = "";
      this.sessionFilter.to = "";
      this.navigate(this.sessionsHash({ id: null, from: "", to: "", offset: 0 }));
    },

    clearProjectFilter() {
      this.navigate(this.sessionsHash({ id: null, projectId: null, offset: 0 }));
    },

    clearQualityFilter() {
      this.navigate(this.sessionsHash({ id: null, quality: "", offset: 0 }));
    },

    backToReturnView() {
      if (!this.sessionReturnHash) return;
      const target = this.sessionReturnHash;
      this.navigate(target);
    },

    returnLabel() {
      if (!this.sessionReturnHash) return "";
      const hash = String(this.sessionReturnHash);
      if (hash.startsWith("#/opportunities") || hash.includes("kind=opportunities")) return "Back to opportunity";
      if (hash.startsWith("#/projects") || hash.startsWith("#/work")) return "Back to project";
      return "Back to insight";
    },

    activeProjectName() {
      if (!this.sessionFilter.projectId) return "";
      const p = this.projects.find((x) => x.id === this.sessionFilter.projectId);
      return p ? p.name : "Project #" + this.sessionFilter.projectId;
    },

    openProjectSessions(projectId) {
      this.closeMobileSidebar();
      this.navigate("#/work?id=" + encodeURIComponent(projectId) + "&tab=sessions");
    },

    sessionsCountLabel() {
      if (this.sessionsLoading && this.sessions.length === 0) return "";
      return `${formatNumber(this.sessions.length)} shown`;
    },

    paginationLabel() {
      if (this.sessionsLoading && this.sessions.length === 0) return "Loading…";
      if (this.sessions.length === 0) return "No sessions";
      const start = this.sessionOffset + 1;
      const end = this.sessionOffset + this.sessions.length;
      return `${formatNumber(start)}–${formatNumber(end)}`;
    },

    sidebarProjects() {
      const sorted = this.projects.slice().sort((a, b) => {
        const diff = this.projectActivityMs(b) - this.projectActivityMs(a);
        if (diff !== 0) return diff;
        return String(a.name || "").localeCompare(String(b.name || ""));
      });
      if (this.projectsExpanded) return sorted;
      return sorted.slice(0, this.sidebarProjectLimit);
    },

    sortProjects(key) {
      if (this.projectSortKey === key) {
        this.projectSortDir = this.projectSortDir === "asc" ? "desc" : "asc";
      } else {
        this.projectSortKey = key;
        this.projectSortDir = key === "name" || key === "primary_language" ? "asc" : "desc";
      }
    },

    filteredProjects() {
      const words = this.searchQuery.trim().toLowerCase().split(/\s+/).filter(Boolean);
      let list = this.projects.slice();
      if (words.length) {
        list = list.filter((p) => {
          const haystack = [p.name, p.root_path, p.primary_language || ""].join(" ").toLowerCase();
          return words.every((word) => haystack.includes(word));
        });
      }
      const key = this.projectSortKey;
      const dir = this.projectSortDir === "asc" ? 1 : -1;
      list.sort((a, b) => {
        let av = a[key];
        let bv = b[key];
        if (key === "primary_language") {
          av = av || "";
          bv = bv || "";
        }
        if (typeof av === "string" || typeof bv === "string") {
          return String(av || "").localeCompare(String(bv || "")) * dir;
        }
        return ((Number(av) || 0) - (Number(bv) || 0)) * dir;
      });
      return list;
    },

    ariaSort(key) {
      if (this.projectSortKey !== key) return "none";
      return this.projectSortDir === "asc" ? "ascending" : "descending";
    },

    sortMark(key) {
      if (this.projectSortKey !== key) return "";
      return this.projectSortDir === "asc" ? " ↑" : " ↓";
    },

    overviewModels() {
      if (!this.overview) return [];
      return (this.overview.top_models || []).map((m) => ({
        ...m,
        model_family: m.model_family || modelFamily(m.model),
      }));
    },

    sortedFilteredModels() {
      const filter = this.modelFamilyFilter;
      const list = this.overviewModels().filter((m) => {
        if (filter === "all") return true;
        return (m.model_family || modelFamily(m.model)) === filter;
      });
      const sort = this.modelSort;
      list.sort((a, b) => {
        let av;
        let bv;
        if (sort === "sessions") {
          av = Number(a.sessions || 0);
          bv = Number(b.sessions || 0);
        } else if (sort === "tokens") {
          av = Number(a.input_tokens || 0) + Number(a.output_tokens || 0);
          bv = Number(b.input_tokens || 0) + Number(b.output_tokens || 0);
        } else {
          av = Number(a.estimated_cost_usd || 0);
          bv = Number(b.estimated_cost_usd || 0);
        }
        if (bv !== av) return bv - av;
        return String(a.model || "").localeCompare(String(b.model || ""));
      });
      return list;
    },

    visibleModels() {
      const list = this.sortedFilteredModels();
      return this.modelsExpanded ? list : list.slice(0, 8);
    },

    toggleModelsExpanded() {
      this.modelsExpanded = !this.modelsExpanded;
    },

    setModelSort(sort) {
      if (sort !== "cost" && sort !== "tokens" && sort !== "sessions") return;
      this.modelSort = sort;
      this.modelsExpanded = false;
    },

    setModelFamilyFilter(family) {
      this.modelFamilyFilter = family;
      this.modelsExpanded = false;
    },

    familyShare() {
      const models = this.overviewModels();
      const totals = new Map();
      let grand = 0;
      for (const m of models) {
        const family = m.model_family || modelFamily(m.model);
        const value =
          this.modelSort === "cost"
            ? Number(m.estimated_cost_usd || 0)
            : Number(m.input_tokens || 0) + Number(m.output_tokens || 0);
        totals.set(family, (totals.get(family) || 0) + value);
        grand += value;
      }
      if (grand <= 0) return [];
      return Array.from(totals.entries())
        .filter(([, value]) => value > 0)
        .sort((a, b) => b[1] - a[1])
        .map(([family, value]) => ({
          family,
          label: familyLabel(family),
          share: (value / grand) * 100,
          color: familyColor(family),
        }));
    },

    modelColor(name) {
      void this.theme; // Alpine draws the dots again when the theme changes.
      return modelColor(name);
    },

    modelFamily,
    familyColor(family) {
      void this.theme;
      return familyColor(family);
    },
    familyLabel,

    dailyUsageRows() {
      return this.overview?.daily_usage || [];
    },

    dailyTotals() {
      const map = new Map();
      for (const row of this.dailyUsageRows()) {
        const prev = map.get(row.day) || { day: row.day, tokens: 0, cache_tokens: 0, cost_usd: 0 };
        prev.tokens += Number(row.tokens || 0);
        prev.cache_tokens += Number(row.cache_tokens || 0);
        prev.cost_usd += Number(row.cost_usd || 0);
        map.set(row.day, prev);
      }
      return Array.from(map.values()).sort((a, b) => a.day.localeCompare(b.day));
    },

    maxToolCalls() {
      const tools = this.overview?.top_tools || [];
      return tools.reduce((m, t) => Math.max(m, Number(t.calls || 0)), 0);
    },

    barWidth(value, max) {
      if (!max || !value) return 0;
      return Math.max(2, Math.round((Number(value) / max) * 100));
    },

    chartPalette() {
      const vars = ["--chart-primary", "--chart-secondary", "--chart-3", "--chart-4", "--chart-5", "--chart-6"];
      const fallback = ["#4874c4", "#738499", "#5b8fa8", "#8a7bb8", "#9a8f7a", "#6b8f7a"];
      return vars.map((name, idx) => cssVar(name) || fallback[idx]);
    },

    formatUsageValue(value) {
      return this.usageMetric === "cost" ? formatUsd(value) : formatCompact(value);
    },

    formatShare(value, total) {
      const percent = total > 0 ? (Number(value || 0) / total) * 100 : 0;
      return percent > 0 && percent < 0.1 ? "<0.1%" : percent.toFixed(1) + "%";
    },

    // Models of the period with every processed token counted.
    usageModels() {
      return this.overviewModels().map((m) => {
        const all =
          Number(m.input_tokens || 0) +
          Number(m.output_tokens || 0) +
          Number(m.cache_read_tokens || 0) +
          Number(m.cache_write_tokens || 0);
        const cost = Number(m.estimated_cost_usd || 0);
        return { ...m, all_tokens: all, value: this.usageMetric === "cost" ? cost : all };
      });
    },

    usageTotal() {
      return this.usageModels().reduce((sum, m) => sum + m.value, 0);
    },

    // Usage per agent, largest first.
    usageAgents() {
      const agents = new Map();
      for (const row of this.dailyUsageRows()) {
        const a = agents.get(row.source) || {
          source: row.source,
          label: this.sourceLabel(row.source),
          color: agentColor(row.source),
          value: 0,
          tokens: 0,
          cost: 0,
          names: new Set(),
        };
        a.value += this.usageMetricValue(row);
        a.tokens += Number(row.tokens || 0) + Number(row.cache_tokens || 0);
        a.cost += Number(row.cost_usd || 0);
        a.names.add(row.model);
        agents.set(row.source, a);
      }
      return Array.from(agents.values())
        .map((a) => ({ ...a, models: a.names.size }))
        .filter((a) => a.tokens > 0 || a.cost > 0)
        .sort((x, y) => y.value - x.value);
    },

    toggleUsageAgent(source) {
      if (this.chartGrouping !== "agent") this.setChartGrouping("agent");
      else this.toggleChartModel(source);
    },

    usageModelRows() {
      const rows = this.usageModels().sort((x, y) => y.value - x.value || y.all_tokens - x.all_tokens);
      const peak = rows.length ? rows[0].value : 0;
      return rows.slice(0, this.modelsExpanded ? rows.length : 10).map((m) => ({
        ...m,
        bar: peak > 0 && m.value > 0 ? Math.max(2, (m.value / peak) * 100) : 0,
      }));
    },

    usageTotals() {
      const o = this.overview || {};
      const input = Number(o.total_input_tokens || 0);
      const output = Number(o.total_output_tokens || 0);
      const read = Number(o.total_cache_read_tokens || 0);
      const write = Number(o.total_cache_write_tokens || 0);
      return [
        { key: "tokens", label: "Processed tokens", value: formatCompact(input + output + read + write) },
        { key: "cache-reads", label: "Cached input", value: formatCompact(read) },
        { key: "cache-writes", label: "Cache writes", value: formatCompact(write) },
        { key: "input-tokens", label: "Uncached input", value: formatCompact(input) },
        { key: "output-tokens", label: "Output", value: formatCompact(output) },
        { key: "tool-calls", label: "Tool calls", value: formatNumber(o.total_tool_calls) },
      ];
    },

    usageShare() {
      const o = this.overview || {};
      const parts =
        this.usageMetric === "cost"
          ? this.usageAgents()
          : [
              { label: "Cached input", value: Number(o.total_cache_read_tokens || 0), color: "#5b9bbd" },
              { label: "Cache writes", value: Number(o.total_cache_write_tokens || 0), color: "#8c7bd1" },
              { label: "Uncached input", value: Number(o.total_input_tokens || 0), color: "#4d9f8a" },
              { label: "Output", value: Number(o.total_output_tokens || 0), color: "#d97757" },
            ];
      const total = parts.reduce((sum, p) => sum + p.value, 0);
      if (total <= 0) return [];
      return parts.filter((p) => p.value > 0).map((p) => ({ ...p, percent: (p.value / total) * 100 }));
    },

    // The past 24 hours only make sense by the hour.
    isHourlyChart() {
      return normalizeDateRangeKind(this.dateRange.kind) === "24h";
    },

    usageStep() {
      if (this.isHourlyChart()) return "hourly";
      return stepForDays(Array.from(new Set(this.dailyUsageRows().map((r) => r.day))).sort());
    },

    usageStepLabel() {
      return { hourly: "Hour", daily: "Day", weekly: "Week", monthly: "Month" }[this.usageStep()];
    },

    usageChartTitle() {
      const step = { hourly: "Hourly", daily: "Daily", weekly: "Weekly", monthly: "Monthly" }[this.usageStep()];
      return step + (this.usageMetric === "cost" ? " cost" : " processed tokens");
    },

    usageTimeRows() {
      const step = this.usageStep();
      const rows = new Map();
      for (const row of this.chartUsageRows(step)) {
        const key = this.usageBucketKey(row.day, step);
        const entry = rows.get(key) || { key, label: this.formatUsageBucketLabel(key, step), agents: {}, cost: 0, tokens: 0 };
        entry.agents[row.source] = (entry.agents[row.source] || 0) + this.usageMetricValue(row);
        entry.cost += Number(row.cost_usd || 0);
        entry.tokens += Number(row.tokens || 0) + Number(row.cache_tokens || 0);
        rows.set(key, entry);
      }
      return Array.from(rows.values()).sort((x, y) => y.key.localeCompare(x.key));
    },

    // Every step between the first and last, so idle time shows as zero.
    filledBuckets(buckets, step) {
      if (buckets.length < 2 || step === "hourly") return buckets;
      const out = [];
      const day = (key) => new Date((key.length === 7 ? key + "-01" : key) + "T00:00:00Z");
      const last = day(buckets[buckets.length - 1]);
      for (const d = day(buckets[0]); d <= last && out.length < 5000; ) {
        const iso = d.toISOString();
        out.push(step === "monthly" ? iso.slice(0, 7) : iso.slice(0, 10));
        if (step === "monthly") d.setUTCMonth(d.getUTCMonth() + 1);
        else d.setUTCDate(d.getUTCDate() + (step === "weekly" ? 7 : 1));
      }
      return out;
    },

    // Value of the selected metric for one usage row.
    usageMetricValue(row) {
      if (this.usageMetric === "cost") return Number(row.cost_usd || 0);
      // Every token the model processed. Cache reads are most of the work of a
      // long agent session, so leaving them out hides whole providers.
      return Number(row.tokens || 0) + Number(row.cache_tokens || 0);
    },

    chartModelNames() {
      // Derive the legend from the same rows being charted (hourly rows come
      // from a different table than daily rows), so no series is silently
      // dropped or misbucketed in any granularity mode.
      const rows = this.chartUsageRows(this.usageStep());
      const byAgent = this.chartGrouping === "agent";
      const totals = new Map();
      for (const row of rows) {
        const key = this.chartSeriesKey(row);
        totals.set(key, (totals.get(key) || 0) + this.usageMetricValue(row));
      }
      const sorted = Array.from(totals.entries()).sort((a, b) => b[1] - a[1]).map(([name]) => name);
      // Agents are few, so all are shown. Models keep a cap so the legend
      // stays readable.
      if (byAgent) return sorted;
      if (sorted.length <= 8) return groupModels(sorted);
      return [...groupModels(sorted.slice(0, 7)), "Other"];
    },

    chartLegend() {
      const names = this.chartModelNames();
      return names.map((name) => ({
        name,
        label: this.chartSeriesLabel(name),
        color: this.chartSeriesColor(name),
      }));
    },

    hasHiddenChartModels() {
      return Object.values(this.hiddenChartModels).some(Boolean);
    },

    resetChartModels() {
      this.hiddenChartModels = {};
      this.$nextTick(() => this.renderCharts());
    },

    isChartModelVisible(name) {
      return !this.hiddenChartModels[name];
    },

    toggleChartModel(name) {
      this.hiddenChartModels = {
        ...this.hiddenChartModels,
        [name]: !this.hiddenChartModels[name],
      };
      this.$nextTick(() => this.renderCharts());
    },

    setChartMode(mode) {
      if (mode !== "total" && mode !== "model") return;
      if (this.chartMode === mode) return;
      this.chartMode = mode;
      this.$nextTick(() => this.renderCharts());
    },

    setChartGrouping(grouping) {
      if (grouping !== "agent" && grouping !== "model") return;
      if (this.chartGrouping === grouping) return;
      this.chartGrouping = grouping;
      this.hiddenChartModels = {};
      this.$nextTick(() => this.renderCharts());
    },

    chartSeriesKey(row) {
      return this.chartGrouping === "agent" ? row.source : baseModel(row.model);
    },

    chartSeriesLabel(key) {
      return this.chartGrouping === "agent" ? this.sourceLabel(key) : key;
    },

    chartSeriesColor(key) {
      return this.chartGrouping === "agent" ? agentColor(key) : this.modelColor(key);
    },

    setUsageMetric(metric) {
      if (!["tokens", "cost"].includes(metric)) return;
      if (this.usageMetric === metric) return;
      this.usageMetric = metric;
      this.$nextTick(() => this.renderCharts());
    },

    setChartStyle(style) {
      if (!["bars", "lines"].includes(style) || this.chartStyle === style) return;
      this.chartStyle = style;
      try {
        localStorage.setItem("palinex-chart-style", style);
      } catch {}
      this.$nextTick(() => {
        this.renderCharts();
        this.renderEvolutionChart();
      });
    },

    async loadHourlyUsage() {
      const token = ++hourlyReq;
      this.hourlyLoading = true;
      this.hourlyError = "";
      try {
        const params = dateRangeParamsFromState(this.dateRange);
        const data = await this.cachedApiJson("/api/usage/hourly", params);
        if (token !== hourlyReq) return;
        this.hourlyUsage = data;
        this.$nextTick(() => this.renderCharts());
      } catch (err) {
        if (token !== hourlyReq) return;
        this.hourlyUsage = null;
        this.hourlyError = "Could not load hourly usage: " + err.message;
      } finally {
        if (token === hourlyReq) this.hourlyLoading = false;
      }
    },

    // Rows for the chart. Hours are converted to the viewer's time zone, and
    // hours without usage are filled in so gaps look like gaps.
    chartUsageRows(granularity) {
      if (granularity !== "hourly") return this.dailyUsageRows();
      return (this.hourlyUsage?.rows || []).map((row) => ({
        ...row,
        day: localHourKey(new Date(row.hour)),
      }));
    },

    // A count next to the number of sessions it came from is a share, not a
    // comparison with a baseline.
    insightBaselineText(finding) {
      const base = finding.baseline_value;
      if (base === null || base === undefined) return "No baseline";
      if (Number(base) === Number(finding.eligible_population)) {
        return "out of " + formatNumber(base);
      }
      return this.formatInsightMetric(base, finding);
    },

    hourlyNote() {
      if (!this.isHourlyChart()) return "";
      if (this.hourlyError) return this.hourlyError;
      if (this.hourlyLoading && !this.hourlyUsage) return "Loading hourly usage…";
      if (!this.hourlyUsage) return "";
      const notes = [`Hours are in your local time (${Intl.DateTimeFormat().resolvedOptions().timeZone}).`];
      if (this.hourlyUsage.shortened_to) {
        notes.push(`Showing the latest 31 days, from ${this.hourlyUsage.shortened_to}.`);
      }
      if (this.hourlyUsage.untimed_tokens > 0) {
        notes.push(`${formatCompact(this.hourlyUsage.untimed_tokens)} tokens have no recorded time and are not shown.`);
      }
      return notes.join(" ");
    },

    usageBucketKey(day, granularity) {
      if (granularity === "monthly") return String(day).slice(0, 7);
      if (granularity === "weekly") {
        const d = new Date(day + "T00:00:00Z");
        if (Number.isNaN(d.getTime())) return day;
        const dow = (d.getUTCDay() + 6) % 7; // Monday = 0
        d.setUTCDate(d.getUTCDate() - dow);
        return d.toISOString().slice(0, 10);
      }
      return day;
    },

    formatUsageBucketLabel(key, granularity) {
      if (granularity === "monthly") {
        // key is "YYYY-MM"; render as "Jun 2026".
        const [y, m] = String(key).split("-");
        const d = new Date(Date.UTC(Number(y), Number(m) - 1, 1));
        if (Number.isNaN(d.getTime())) return key;
        return d.toLocaleDateString(undefined, { month: "short", year: "numeric", timeZone: "UTC" });
      }
      if (granularity === "weekly") return "Week of " + formatDayShort(key);
      if (granularity === "hourly") return formatDayShort(key.slice(0, 10)) + " " + key.slice(11);
      return formatDayShort(key);
    },

    setupChartObserver() {
      const el = document.getElementById("chart-daily");
      if (!el) return;
      if (!charts.observer && typeof ResizeObserver !== "undefined") {
        charts.observer = new ResizeObserver((entries) => {
          for (const entry of entries) {
            if (entry.contentRect.width > 0) {
              if (charts.daily && !charts.daily.isDisposed()) charts.daily.resize();
              else this.renderCharts();
            }
          }
        });
      }
      if (charts.observer && charts.observedEl !== el) {
        if (charts.observedEl) charts.observer.unobserve(charts.observedEl);
        charts.observer.observe(el);
        charts.observedEl = el;
      }
    },

    renderCharts() {
      if (!this.overview || typeof echarts === "undefined") return;
      const el = document.getElementById("chart-daily");
      if (!el || el.clientWidth === 0) return;
      const hourly = this.isHourlyChart();
      const rows = this.chartUsageRows(this.usageStep());
      if (rows.length === 0) {
        if (hourly && charts.daily && !charts.daily.isDisposed()) charts.daily.clear();
        return;
      }

      if (!charts.daily || charts.daily.isDisposed() || charts.daily.getDom() !== el) {
        if (charts.daily && !charts.daily.isDisposed()) charts.daily.dispose();
        charts.daily = echarts.init(el, null, { renderer: "canvas" });
      }

      const rawDays = Array.from(new Set(rows.map((r) => r.day))).sort();
      const granularity = hourly ? "hourly" : stepForDays(rawDays);
      const legend = this.chartLegend();
      const palette = this.chartPalette();
      const metric = this.usageMetric;
      const primaryColor = cssVar("--chart-primary") || palette[0];
      const metricValue = (row) => this.usageMetricValue(row);

      const allNames = legend.map((item) => item.name);
      const topSet = new Set(allNames.filter((name) => name !== "Other"));
      const hasOther = allNames.includes("Other");
      const bucketSet = new Set();
      const values = new Map();
      for (const row of rows) {
        const bucket = this.usageBucketKey(row.day, granularity);
        bucketSet.add(bucket);
        const seriesKey = this.chartSeriesKey(row);
        const modelKey = topSet.has(seriesKey) ? seriesKey : hasOther ? "Other" : null;
        if (!modelKey) continue;
        const key = bucket + "|" + modelKey;
        values.set(key, (values.get(key) || 0) + metricValue(row));
      }
      const windowFrom = hourly ? this.hourlyUsage?.window_from : null;
      const windowTo = hourly ? this.hourlyUsage?.window_to : null;
      const buckets = hourly
        ? hourRange(bucketSet, windowFrom, windowTo)
        : this.filledBuckets(Array.from(bucketSet).sort(), granularity);
      const colorByName = new Map(legend.map((item) => [item.name, item.color]));
      const visibleNames = allNames.filter((name) => this.isChartModelVisible(name));

      const series = visibleNames.map((name) => {
        const color = colorByName.get(name) || primaryColor;
        const data = buckets.map((bucket) => values.get(bucket + "|" + name) || 0);
        return chartSeries(this.chartStyle, { name, color, data });
      });
      if (this.chartStyle === "bars") roundBarTops(series);

      const text = cssVar("--text");
      const muted = cssVar("--text-muted");
      const grid = cssVar("--chart-grid");
      const surface = cssVar("--surface");
      const border = cssVar("--border-strong");
      const formatValue = (value) =>
        metric === "cost" ? formatUsd(value) : formatNumber(Math.round(value));

      const option = {
        animation: false,
        backgroundColor: "transparent",
        color: series.map((item) => item.itemStyle.color),
        grid: { left: 56, right: 18, top: 12, bottom: 28 },
        tooltip: {
          trigger: "axis",
          confine: true,
          className: "usage-tooltip",
          backgroundColor: surface,
          borderColor: border,
          borderWidth: 1,
          padding: [8, 10],
          textStyle: { color: text, fontSize: 12 },
          axisPointer: chartPointer(this.chartStyle, muted),
          formatter: (params) => {
            if (!Array.isArray(params) || params.length === 0) return "";
            const rawBucket = String(params[0].axisValue ?? "");
            const head = escapeHtml(this.formatUsageBucketLabel(rawBucket, granularity));
            const items = params
              .map((p) => ({
                marker: p.marker || "",
                name: this.chartSeriesLabel(String(p.seriesName || "")),
                value: Number(p.value || 0),
              }))
              .filter((item) => item.value > 0)
              .sort((a, b) => b.value - a.value);
            const total = items.reduce((sum, item) => sum + item.value, 0);
            const lines = [
              `<div style="display:flex;justify-content:space-between;gap:16px;font-weight:600;margin-bottom:4px"><span>${head}</span><span style="font-variant-numeric:tabular-nums">${formatValue(total)}</span></div>`,
            ];
            for (const item of items) {
              const pct = total > 0 ? ((item.value / total) * 100).toFixed(1) + "%" : "0.0%";
              lines.push(
                `<div style="display:flex;justify-content:space-between;gap:14px"><span>${item.marker}${escapeHtml(item.name)}</span><span style="font-variant-numeric:tabular-nums">${formatValue(item.value)} <span style="color:${escapeHtml(muted)};font-size:11px">(${pct})</span></span></div>`
              );
            }
            return lines.join("");
          },
        },
        xAxis: {
          type: "category",
          data: buckets,
          boundaryGap: this.chartStyle === "bars",
          axisLine: { lineStyle: { color: grid } },
          axisTick: { show: false },
          axisLabel: {
            color: muted,
            fontSize: 11,
            hideOverlap: true,
            formatter: (value) => this.formatUsageBucketLabel(value, granularity),
          },
        },
        yAxis: {
          type: "value",
          splitNumber: 4,
          axisLine: { show: false },
          axisTick: { show: false },
          axisLabel: {
            color: muted,
            fontSize: 11,
            formatter: (value) => (value === 0 ? "0" : metric === "cost" ? "$" + formatCompact(value) : formatCompact(value)),
          },
          splitLine: { lineStyle: { color: grid } },
        },
        series,
      };

      charts.daily.setOption(option, true);
    },

    // Projects whose name or folder matches the query. Shown above session
    // hits in the palette because "open that project" is usually the intent.
    searchProjectMatches(q) {
      const words = String(q || "").trim().toLowerCase().split(/\s+/).filter(Boolean);
      if (!words.length) return [];
      return (this.projects || [])
        .filter((p) => {
          const haystack = [p.name, p.root_path, p.primary_language || ""].join(" ").toLowerCase();
          return words.every((word) => haystack.includes(word));
        })
        .slice(0, 6);
    },

    async loadWorkFilters() {
      if (this.workFiltersLoaded) return;
      try {
        const data = await fetchJson("/api/work/filters");
        this.workFilters = {
          sources: Array.isArray(data?.sources) ? data.sources : [],
          models: Array.isArray(data?.models) ? data.models : [],
        };
        this.workFiltersLoaded = true;
      } catch {
        // The filters are a convenience; search still works without them.
      }
    },

    workSearchActive() {
      return Boolean(
        this.searchQuery.trim() ||
          this.workFilterSource ||
          this.workFilterModel ||
          this.workFilterProject ||
          this.workFilterFrom ||
          this.workFilterTo
      );
    },

    hasWorkFilters() {
      return Boolean(
        this.workFilterSource || this.workFilterModel || this.workFilterProject || this.workFilterFrom || this.workFilterTo
      );
    },

    workFilterParams() {
      const params = new URLSearchParams();
      const q = this.searchQuery.trim();
      if (q) params.set("q", q);
      if (this.workFilterSource) params.set("agent", this.workFilterSource);
      if (this.workFilterModel) params.set("model", this.workFilterModel);
      if (this.workFilterProject) params.set("project", this.workFilterProject);
      if (this.workFilterFrom) params.set("from", this.workFilterFrom);
      if (this.workFilterTo) params.set("to", this.workFilterTo);
      return params;
    },

    updateWorkHash() {
      if (!history.replaceState) return;
      const params = new URLSearchParams();
      const q = this.searchQuery.trim();
      if (q) params.set("q", q);
      if (this.workFilterSource) params.set("agent", this.workFilterSource);
      if (this.workFilterModel) params.set("model", this.workFilterModel);
      if (this.workFilterProject) params.set("filter_project", this.workFilterProject);
      if (this.workFilterFrom) params.set("from", this.workFilterFrom);
      if (this.workFilterTo) params.set("to", this.workFilterTo);
      if (this.selectedProjectId && !this.workSearchActive()) {
        params.set("id", String(this.selectedProjectId));
        if (this.projectTab && this.projectTab !== "intelligence") params.set("tab", this.projectTab);
      }
      const query = params.toString();
      history.replaceState(null, "", "#/work" + (query ? "?" + query : ""));
    },

    applyWorkQuery(params) {
      this.searchQuery = params.get("q") || "";
      this.workFilterSource = params.get("agent") || "";
      this.workFilterModel = params.get("model") || "";
      this.workFilterProject = params.get("filter_project") || "";
      this.workFilterFrom = params.get("from") || "";
      this.workFilterTo = params.get("to") || "";
      if (!this.workSearchActive()) this.clearSearchState();
    },

    clearSearchState() {
      if (searchDebounce) clearTimeout(searchDebounce);
      searchReq++;
      this.searchResults = [];
      this.workProjectsResults = [];
      this.recallResults = [];
      this.searchState = "initial";
      this.searchError = "";
      this.lastSearchQuery = "";
      this.searchSelectedIndex = 0;
    },

    onSearchInput() {
      if (searchDebounce) clearTimeout(searchDebounce);
      this.updateWorkHash();
      if (!this.workSearchActive()) {
        this.clearSearchState();
        return;
      }
      this.searchState = "searching";
      searchDebounce = setTimeout(() => this.runSearch(), 250);
    },

    onWorkFilterChange() {
      if (searchDebounce) clearTimeout(searchDebounce);
      this.updateWorkHash();
      if (!this.workSearchActive()) {
        this.clearSearchState();
        return;
      }
      this.runSearch();
    },

    clearWorkFilters() {
      this.workFilterSource = "";
      this.workFilterModel = "";
      this.workFilterProject = "";
      this.workFilterFrom = "";
      this.workFilterTo = "";
      this.onWorkFilterChange();
    },

    async runSearch() {
      const q = this.searchQuery.trim();
      if (!this.projectsLoaded && !this.projectsLoading) this.loadProjects();
      if (!this.workSearchActive()) {
        this.clearSearchState();
        return;
      }
      const token = ++searchReq;
      this.searchState = "searching";
      this.searchError = "";
      try {
        const data = await fetchJson("/api/work/search?" + this.workFilterParams().toString());
        if (token !== searchReq) return;
        this.searchResults = Array.isArray(data?.sessions) ? data.sessions : [];
        this.workProjectsResults = Array.isArray(data?.projects) ? data.projects : [];
        this.recallResults = Array.isArray(data?.fixes) ? data.fixes : [];
        this.lastSearchQuery = q;
        this.searchState =
          this.searchResults.length || this.workProjectsResults.length || this.recallResults.length ? "results" : "empty";
        this.searchSelectedIndex = 0;
      } catch (err) {
        if (token !== searchReq) return;
        this.workProjectsResults = [];
        this.recallResults = [];
        this.searchError = "Search failed: " + err.message;
        this.searchState = "error";
      }
    },

    openSearch(query) {
      this.clearSearch();
      this.searchQuery = query || "";
    },

    clearSearch() {
      this.clearSearchState();
      this.searchQuery = "";
      this.workFilterSource = "";
      this.workFilterModel = "";
      this.workFilterProject = "";
      this.workFilterFrom = "";
      this.workFilterTo = "";
      this.updateWorkHash();
    },

    moveSearchSelection(delta) {
      if (this.searchState !== "results" || !this.searchResults.length) return;
      const len = this.searchResults.length;
      this.searchSelectedIndex = (this.searchSelectedIndex + delta + len) % len;
      this.$nextTick(() => {
        const el = document.querySelector(".search-result.selected");
        if (el && el.scrollIntoView) el.scrollIntoView({ block: "nearest" });
      });
    },

    openSelectedSearchResult() {
      if (this.searchResults.length) {
        const idx = Math.min(Math.max(this.searchSelectedIndex, 0), this.searchResults.length - 1);
        this.jumpToSession(this.searchResults[idx].session_id);
      }
    },

    jumpToSession(sessionId) {
      this.closeMobileSidebar();
      this.navigate("#/sessions/" + encodeURIComponent(sessionId));
    },

    openPalette() {
      this.searchPaletteOpen = true;
      this.paletteQuery = "";
      this.paletteResults = [];
      this.paletteProjectResults = [];
      this.paletteFixResults = [];
      this.paletteState = "initial";
      this.paletteError = "";
      this.lastPaletteQuery = "";
      this.paletteSelectedIndex = 0;
      this.$nextTick(() => {
        if (this.$refs.paletteInput) this.$refs.paletteInput.focus();
      });
    },

    closePalette() {
      if (paletteDebounce) clearTimeout(paletteDebounce);
      paletteReq++;
      this.searchPaletteOpen = false;
    },

    onPaletteInput() {
      if (paletteDebounce) clearTimeout(paletteDebounce);
      const q = this.paletteQuery.trim();
      if (!this.projectsLoaded && !this.projectsLoading) this.loadProjects();
      this.paletteProjectResults = this.searchProjectMatches(q);
      if (!q) {
        paletteReq++;
        this.paletteResults = [];
        this.paletteFixResults = [];
        this.paletteState = "initial";
        this.paletteError = "";
        this.lastPaletteQuery = "";
        this.paletteSelectedIndex = 0;
        return;
      }
      this.paletteFixResults = [];
      this.paletteState = "searching";
      paletteDebounce = setTimeout(() => this.runPaletteSearch(), 220);
    },

    async runPaletteSearch() {
      const q = this.paletteQuery.trim();
      if (!q) {
        this.paletteState = "initial";
        return;
      }
      const token = ++paletteReq;
      this.paletteState = "searching";
      this.paletteError = "";
      this.paletteProjectResults = this.searchProjectMatches(q);
      try {
        const data = await fetchJson("/api/work/search?q=" + encodeURIComponent(q));
        if (token !== paletteReq) return;
        this.paletteResults = Array.isArray(data?.sessions) ? data.sessions : [];
        if (Array.isArray(data?.projects) && data.projects.length) this.paletteProjectResults = data.projects;
        this.paletteFixResults = Array.isArray(data?.fixes) ? data.fixes : [];
        this.lastPaletteQuery = q;
        this.paletteState =
          this.paletteResults.length || this.paletteProjectResults.length || this.paletteFixResults.length ? "results" : "empty";
        this.paletteSelectedIndex = 0;
      } catch (err) {
        if (token !== paletteReq) return;
        this.paletteError = "Search failed: " + err.message;
        this.paletteState = "error";
      }
    },

    clearPalette() {
      if (paletteDebounce) clearTimeout(paletteDebounce);
      paletteReq++;
      this.paletteQuery = "";
      this.paletteResults = [];
      this.paletteFixResults = [];
      this.paletteState = "initial";
      this.paletteError = "";
      this.lastPaletteQuery = "";
      this.paletteSelectedIndex = 0;
      this.$nextTick(() => {
        if (this.$refs.paletteInput) this.$refs.paletteInput.focus();
      });
    },

    movePaletteSelection(delta) {
      if (this.paletteState !== "results" || !this.paletteResults.length) return;
      const len = this.paletteResults.length;
      this.paletteSelectedIndex = (this.paletteSelectedIndex + delta + len) % len;
      this.$nextTick(() => {
        const el = document.querySelector(".palette-result.selected");
        if (el && el.scrollIntoView) el.scrollIntoView({ block: "nearest" });
      });
    },

    openSelectedPaletteResult() {
      if (this.paletteState === "results" && this.paletteResults.length) {
        const idx = Math.min(Math.max(this.paletteSelectedIndex, 0), this.paletteResults.length - 1);
        this.jumpToSessionFromPalette(this.paletteResults[idx].session_id);
      } else if (this.paletteQuery.trim()) {
        this.openSearchViewFromPalette();
      }
    },

    openPaletteProject(projectId) {
      this.closePalette();
      this.openSearchProject(projectId);
    },

    jumpToSessionFromPalette(sessionId) {
      this.closePalette();
      this.jumpToSession(sessionId);
    },

    openSearchViewFromPalette() {
      const q = this.paletteQuery.trim();
      this.closePalette();
      this.navigate(q ? "#/work?q=" + encodeURIComponent(q) : "#/work");
    },

    openSearchProject(projectId) {
      this.closePalette();
      this.openProjectDetail(projectId);
    },

    openPaletteFix(fix) {
      const q = this.paletteQuery.trim();
      this.closePalette();
      if (fix?.session_id) this.jumpToSession(fix.session_id);
      else this.navigate(q ? "#/work?q=" + encodeURIComponent(q) : "#/work");
    },

    /** WSL systems that do not run, so a scan does not read them. */
    stoppedWsl() {
      return (this.status?.wsl || []).filter((d) => !d.running);
    },

    /** Whether the history has sessions from this WSL system. */
    wslWasRead(distro) {
      return (this.status?.sources || []).some((s) =>
        String(s.root_path || "").split("\n").some((folder) => folder.replaceAll("\\", "/").includes(`/${distro.name}/`)));
    },

    wslState(distro) {
      if (distro.running) return "Running. Each scan reads it.";
      return this.wslWasRead(distro) ? "Stopped. Its earlier sessions stay in Palinex." : "Stopped. Not read yet.";
    },

    /** Scan again. `wsl` names a stopped WSL system to start and read. */
    async rescan(wsl = "") {
      if (this.runBlockedByScan()) return;
      this.scanning = true;
      this.newDataAvailable = false;
      this.dismissToast();
      clearUiApiCache();
      // Follow the progress while the request waits for the end of the scan.
      const follow = setTimeout(() => this.loadStatus(), 300);
      try {
        const s = await fetchJson("/api/scan" + (wsl ? "?wsl=" + encodeURIComponent(wsl) : ""), { method: "POST" });
        let msg = `Scanned ${pluralize(s.files_scanned, "updated file")}, ${formatNumber(s.files_skipped)} unchanged; indexed ${pluralize(s.sessions_indexed, "session")}, ${pluralize(s.events_indexed, "event")}.`;
        const errors = Array.isArray(s.errors) ? s.errors : [];
        if (errors.length) {
          msg += ` ${pluralize(errors.length, "source issue")}: ${errors.slice(0, 2).join("; ")}${errors.length > 2 ? "…" : ""}`;
        }
        this.setToast(msg, errors.length > 0);
        clearUiApiCache();
        await Promise.all([this.loadStatus(), this.loadProjects()]);
        if (this.view === "home" || this.overview) await this.loadOverview();
        await this.refreshCurrentViewData();
      } catch (err) {
        this.setToast("Scan failed: " + err.message, true);
        await this.loadStatus();
      } finally {
        clearTimeout(follow);
        this.scanning = false;
      }
    },

    async loadDataQuality() {
      const token = ++dataQualityReq;
      this.dataQualityLoading = true;
      this.dataQualityError = "";
      try {
        const data = await fetchJson("/api/data-quality");
        if (token !== dataQualityReq) return;
        this.dataQuality = data;
      } catch (err) {
        if (token !== dataQualityReq) return;
        this.dataQualityError = "Could not load data quality: " + err.message;
      } finally {
        if (token === dataQualityReq) this.dataQualityLoading = false;
      }
    },

    async recomputeAttributions() {
      if (this.recomputing) return;
      this.recomputing = true;
      this.dismissToast();
      try {
        const s = await fetchJson("/api/projects/recompute", { method: "POST" });
        this.setToast(`Re-evaluated ${pluralize(s.scanned_sessions, "session")}: ${formatNumber(s.explicit)} explicit, ${formatNumber(s.inferred)} inferred, ${formatNumber(s.unresolved)} unresolved, ${formatNumber(s.changed)} changed.`);
        await Promise.all([this.loadDataQuality(), this.loadStatus(), this.loadProjects()]);
        await this.refreshCurrentViewData();
      } catch (err) {
        this.setToast("Project link re-evaluation failed: " + err.message, true);
      } finally {
        this.recomputing = false;
      }
    },

    // Trends: facts from the server; trends.js draws every period from them.
    async loadTrends() {
      const root = document.getElementById("trends-root");
      const slot = document.getElementById("trends-compare");
      if (!root || !slot || typeof PalinexTrends === "undefined") return;
      this.trendsLoading = true;
      this.trendsError = "";
      try {
        const facts = await this.cachedApiJson("/api/trends/facts", null, () => this.loadTrends());
        if (this.view !== "activity" || this.activityTab !== "trends") return;
        PalinexTrends.show({ facts, range: this.dateRangeResolved(), root, slot });
        this.trendsShown = true;
      } catch (err) {
        this.trendsError = "Could not load Trends: " + err.message;
      } finally {
        this.trendsLoading = false;
      }
    },

    async loadHarnessAttribution() {
      this.harnessAttributionLoading = true;
      this.harnessAttributionError = "";
      const dates = resolveDateRangeDates(this.dateRange.kind, this.dateRange.from, this.dateRange.to);
      const params = new URLSearchParams();
      params.set("range", dates.kind);
      if (dates.from) params.set("from", dates.from);
      if (dates.to) params.set("to", dates.to);
      params.set("min_sessions", "2");
      try {
        this.harnessAttribution = await this.cachedApiJson(
          "/api/analytics/harness-attribution",
          params,
          () => this.loadHarnessAttribution()
        );
      } catch (err) {
        this.harnessAttribution = null;
        this.harnessAttributionError = "Could not load harness attribution: " + err.message;
      } finally {
        this.harnessAttributionLoading = false;
      }
    },

    openAttributionEnvironments(cell) {
      const ids = cell?.linked_environment_ids || [];
      this.navigate(ids.length ? "#/environments?id=" + encodeURIComponent(ids[0]) : "#/environments");
    },

    async loadEvolution() {
      this.loadTrendComparison();
      const token = ++evolutionReq;
      this.evolutionLoading = true;
      this.evolutionError = "";
      const params = dateRangeParamsFromState(this.dateRange);
      params.set("metric", this.evolutionMetric);
      params.set("breakdown", this.evolutionBreakdown);
      params.set("granularity", "auto");
      try {
        const data = await this.cachedApiJson("/api/evolution", params, () => this.loadEvolution());
        if (token !== evolutionReq) return;
        this.evolution = data;
        this.hiddenEvolutionSeries = {};
        if (!this.selectedEvolutionModel || !(data.models || []).some((m) => m.model === this.selectedEvolutionModel)) {
          this.selectedEvolutionModel = data.models && data.models.length ? data.models[0].model : null;
        }
        await this.$nextTick(() => {
          this.setupEvolutionChartObserver();
          this.renderEvolutionChart();
        });
      } catch (err) {
        if (token !== evolutionReq) return;
        this.evolutionError = "Could not load historical activity: " + err.message;
      } finally {
        if (token === evolutionReq) this.evolutionLoading = false;
      }
    },

    setupEvolutionChartObserver() {
      const el = document.getElementById("chart-evolution");
      if (!el) return;
      if (!charts.evolutionObserver && typeof ResizeObserver !== "undefined") {
        charts.evolutionObserver = new ResizeObserver((entries) => {
          for (const entry of entries) {
            if (entry.contentRect.width > 0) {
              if (charts.evolution && !charts.evolution.isDisposed()) charts.evolution.resize();
              else this.renderEvolutionChart();
            }
          }
        });
      }
      if (charts.evolutionObserver && charts.evolutionObservedEl !== el) {
        if (charts.evolutionObservedEl) charts.evolutionObserver.unobserve(charts.evolutionObservedEl);
        charts.evolutionObserver.observe(el);
        charts.evolutionObservedEl = el;
      }
    },

    evolutionSeriesColor(key, idx, breakdown, palette) {
      if (key === "Other") return cssVar("--text-muted");
      if (breakdown === "model") return this.modelColor(key);
      if (breakdown === "family") {
        // Backend family keys are lowercase; "multiple" (multi-family
        // sessions) needs its own color so it does not collide with "other".
        if (key === "multiple") return cssVar("--text-muted") || "#64748b";
        if (key === "other") return "#94a3b8";
        return familyColor(key);
      }
      return palette[idx % palette.length];
    },

    evolutionDisplaySeries() {
      const ev = this.evolution;
      if (!ev) return [];
      const palette = this.chartPalette();
      const breakdown = this.evolutionBreakdown;
      const mode = this.evolutionMode;
      if (mode === "total" || breakdown === "none") {
        const values = (ev.buckets || []).map((b) => bucketMetricValue(b, ev.metric));
        const total = values.reduce((a, b) => a + b, 0);
        return [
          {
            key: "total",
            label: "Total",
            values,
            total,
            color: cssVar("--chart-primary") || palette[0],
          },
        ];
      }
      const sorted = (ev.series || []).slice().sort((a, b) => b.total - a.total);
      // Families are few (~6); never truncate them. Other breakdowns keep a
      // top-N cap so the legend stays readable.
      const cap = breakdown === "family" ? sorted.length : breakdown === "source" ? 12 : 8;
      const top = sorted.slice(0, cap);
      const rest = sorted.slice(cap);
      const items = top.map((s, idx) => ({
        key: s.key,
        label: s.label,
        values: (s.values || []).slice(),
        total: s.total,
        color: this.evolutionSeriesColor(s.key, idx, breakdown, palette),
      }));
      if (rest.length > 0) {
        const values = (ev.buckets || []).map((_, idx) =>
          rest.reduce((sum, s) => sum + (s.values?.[idx] || 0), 0)
        );
        items.push({
          key: "Other",
          label: "Other",
          values,
          total: values.reduce((a, b) => a + b, 0),
          color: cssVar("--text-muted"),
        });
      }
      return items;
    },

    evolutionLegend() {
      if (!this.evolution) return [];
      if (this.evolutionMode === "total" || this.evolutionBreakdown === "none") return [];
      return this.evolutionDisplaySeries().map((s) => ({ key: s.key, label: s.label, color: s.color }));
    },

    isEvolutionSeriesVisible(key) {
      return !this.hiddenEvolutionSeries[key];
    },

    hasHiddenEvolutionSeries() {
      return Object.values(this.hiddenEvolutionSeries).some(Boolean);
    },

    toggleEvolutionSeries(key) {
      this.hiddenEvolutionSeries = {
        ...this.hiddenEvolutionSeries,
        [key]: !this.hiddenEvolutionSeries[key],
      };
      this.$nextTick(() => this.renderEvolutionChart());
    },

    isolateEvolutionSeries(key) {
      const keys = this.evolutionDisplaySeries().map((s) => s.key);
      const onlyThisVisible = keys.every((k) => (k === key ? !this.hiddenEvolutionSeries[k] : !!this.hiddenEvolutionSeries[k]));
      if (onlyThisVisible) {
        this.hiddenEvolutionSeries = {};
      } else {
        const next = {};
        for (const k of keys) next[k] = k !== key;
        this.hiddenEvolutionSeries = next;
      }
      this.$nextTick(() => this.renderEvolutionChart());
    },

    resetEvolutionSeries() {
      this.hiddenEvolutionSeries = {};
      this.$nextTick(() => this.renderEvolutionChart());
    },

    evolutionScopeNote() {
      if (!this.evolution) return "";
      const metricLabels = {
        sessions: "Sessions",
        tokens: "Tokens (input + output)",
        cost: "Estimated cost",
        tool_calls: "Tool calls",
        active_projects: "Active projects",
        corrections: "Correction signals",
        errors: "Error signals",
      };
      metricLabels.tokens_with_cache = "Processed tokens";
      const range =
        this.evolution.range_from || this.evolution.range_to
          ? `${this.evolution.range_from || "…"} → ${this.evolution.range_to || "…"}`
          : "All recorded dates";
      return `${range} · ${this.evolution.granularity} buckets · ${metricLabels[this.evolution.metric] || this.evolution.metric}`;
    },

    renderEvolutionChart() {
      if (!this.evolution || typeof echarts === "undefined") return;
      const el = document.getElementById("chart-evolution");
      if (!el || el.clientWidth === 0) return;
      if (!charts.evolution || charts.evolution.isDisposed() || charts.evolution.getDom() !== el) {
        if (charts.evolution && !charts.evolution.isDisposed()) charts.evolution.dispose();
        charts.evolution = echarts.init(el, null, { renderer: "canvas" });
        charts.evolution.on("click", (params) => this.onEvolutionChartClick(params));
      }
      const ev = this.evolution;
      const labels = (ev.buckets || []).map((b) => formatBucketLabel(b.start, ev.granularity));
      const display = this.evolutionDisplaySeries();
      const mode = this.evolutionMode;
      const breakdown = this.evolutionBreakdown;
      const isBreakdown = breakdown !== "none" && mode !== "total";
      const totals = (ev.buckets || []).map((b) => bucketMetricValue(b, ev.metric));
      const visible = display.filter((item) => this.isEvolutionSeriesVisible(item.key));
      const share = mode === "percentage";
      let series;
      if (!isBreakdown) {
        const item = display[0] || { values: totals, color: cssVar("--chart-primary") };
        series = [
          chartSeries(this.chartStyle, { name: "Total", color: item.color, data: item.values }),
        ];
      } else {
        series = visible.map((item) => {
          const values =
            mode === "percentage"
              ? item.values.map((v, idx) => (totals[idx] > 0 ? (v / totals[idx]) * 100 : 0))
              : item.values;
          return chartSeries(this.chartStyle, { name: item.label, color: item.color, data: values, share });
        });
      }
      const text = cssVar("--text");
      const muted = cssVar("--text-muted");
      const grid = cssVar("--chart-grid");
      const surface = cssVar("--surface");
      const border = cssVar("--border-strong");
      const formatValue = (value) =>
        mode === "percentage" && isBreakdown
          ? Number(value).toFixed(1) + "%"
          : formatEvolutionValue(value, ev.metric);
      const option = {
        animation: false,
        backgroundColor: "transparent",
        color: series.map((s) => s.itemStyle.color),
        grid: { left: 60, right: 18, top: 12, bottom: 30 },
        tooltip: {
          trigger: "axis",
          confine: true,
          backgroundColor: surface,
          borderColor: border,
          borderWidth: 1,
          padding: [8, 10],
          textStyle: { color: text, fontSize: 12 },
          axisPointer: chartPointer(this.chartStyle, muted),
          formatter: (params) => {
            if (!Array.isArray(params) || params.length === 0) return "";
            const head = escapeHtml(String(params[0].axisValue ?? ""));
            const items = params
              .map((p) => ({
                marker: p.marker || "",
                name: String(p.seriesName || ""),
                value: Number(p.value || 0),
              }))
              .filter((item) => item.value > 0)
              .sort((a, b) => b.value - a.value);
            const total = items.reduce((sum, item) => sum + item.value, 0);
            const totalDisplay =
              mode === "percentage" && isBreakdown ? "" : formatValue(total);
            const lines = [
              `<div style="display:flex;justify-content:space-between;gap:16px;font-weight:600;margin-bottom:4px"><span>${head}</span><span style="font-variant-numeric:tabular-nums">${totalDisplay}</span></div>`,
            ];
            for (const item of items) {
              const pct =
                mode !== "percentage" && items.length > 1 && total > 0
                  ? ` <span style="color:${escapeHtml(muted)};font-size:11px">(${((item.value / total) * 100).toFixed(1)}%)</span>`
                  : "";
              lines.push(
                `<div style="display:flex;justify-content:space-between;gap:14px"><span>${item.marker}${escapeHtml(item.name)}</span><span style="font-variant-numeric:tabular-nums">${formatValue(item.value)}${pct}</span></div>`
              );
            }
            return lines.join("");
          },
        },
        xAxis: {
          type: "category",
          data: labels,
          boundaryGap: this.chartStyle === "bars",
          axisLine: { lineStyle: { color: grid } },
          axisTick: { show: false },
          axisLabel: { color: muted, fontSize: 11, hideOverlap: true },
        },
        yAxis: {
          type: "value",
          splitNumber: 4,
          max: mode === "percentage" && isBreakdown ? 100 : null,
          axisLine: { show: false },
          axisTick: { show: false },
          axisLabel: {
            color: muted,
            fontSize: 11,
            formatter: (value) =>
              mode === "percentage" && isBreakdown
                ? value + "%"
                : formatEvolutionValue(value, ev.metric, true),
          },
          splitLine: { lineStyle: { color: grid } },
        },
        series,
      };
      charts.evolution.setOption(option, true);
    },

    onEvolutionChartClick(params) {
      if (!this.evolution || !params || !params.seriesName) return;
      const item = this.evolutionDisplaySeries().find((s) => s.label === params.seriesName);
      if (!item) return;
      if (this.evolutionBreakdown === "project" && item.key.startsWith("p:")) {
        const id = item.key.slice(2);
        this.navigate("#/sessions?project=" + encodeURIComponent(id));
      } else if (this.evolutionBreakdown === "source" && item.key) {
        this.navigate("#/sessions?source=" + encodeURIComponent(item.key));
      }
    },

    selectEvolutionModel(model) {
      this.selectedEvolutionModel = model;
    },

    selectedModelHistory() {
      if (!this.evolution || !this.selectedEvolutionModel) return null;
      return (this.evolution.models || []).find((m) => m.model === this.selectedEvolutionModel) || null;
    },

    filteredEvolutionProjects() {
      if (!this.evolution) return [];
      const projects = this.evolution.projects || [];
      const filter = this.projectLifecycleFilter;
      if (filter === "all") return projects;
      const now = new Date();
      const today = new Date(Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), now.getUTCDate()));
      const newThreshold = new Date(today.getTime() - 30 * 86400000);
      const newThresholdStr = isoDayUTC(newThreshold);
      return projects.filter((p) => {
        const days = p.days_since_last_activity;
        if (filter === "recent") return days !== null && days !== undefined && days <= 30;
        if (filter === "new") return !!p.first_activity && p.first_activity >= newThresholdStr;
        if (filter === "returning") return !!p.returning;
        if (filter === "inactive30") return days !== null && days !== undefined && days > 30;
        if (filter === "inactive90") return days !== null && days !== undefined && days > 90;
        if (filter === "inactive180") return days !== null && days !== undefined && days > 180;
        return true;
      });
    },

    insightsHash({ insightId = this.selectedInsightId, includeInsight = !!insightId } = {}) {
      const params = dateRangeParamsFromState(this.dateRange);
      if (this.insightCategory && this.insightCategory !== "all") params.set("category", this.insightCategory);
      if (this.insightProjectId) params.set("project_id", String(this.insightProjectId));
      if (this.insightSource) params.set("source", this.insightSource);
      if (includeInsight && insightId) {
        params.set("insight", String(insightId));
        if (this.insightDetailTab) params.set("tab", this.insightDetailTab);
        if (this.insightSessionsFrom) params.set("ev_from", this.insightSessionsFrom);
        if (this.insightSessionsTo) params.set("ev_to", this.insightSessionsTo);
      }
      const q = params.toString();
      return "#/insights" + (q ? "?" + q : "");
    },

    updateInsightsUrl({ insightId = this.selectedInsightId, replace = true } = {}) {
      const hash = this.insightsHash({ insightId });
      if (replace && history.replaceState) history.replaceState(null, "", hash);
      else if (location.hash !== hash) location.hash = hash;
    },

    async loadInsights() {
      const token = ++insightsReq;
      this.insightsLoading = true;
      this.insightsError = "";
      const params = dateRangeParamsFromState(this.dateRange);
      if (this.insightCategory && this.insightCategory !== "all") params.set("category", this.insightCategory);
      if (this.insightProjectId) params.set("project_id", String(this.insightProjectId));
      if (this.insightSource) params.set("source", this.insightSource);
      try {
        const data = await this.cachedApiJson("/api/insights", params, () => this.loadInsights());
        if (token !== insightsReq) return;
        this.insights = Array.isArray(data) ? data : [];
        this.expandedInsights = {};
      } catch (err) {
        if (token !== insightsReq) return;
        this.insightsError = "Could not load insights: " + err.message;
      } finally {
        if (token === insightsReq) this.insightsLoading = false;
      }
    },

    onInsightFilterChange() {
      this.selectedInsightId = null;
      this.insightDetail = null;
      this.insightDetailError = "";
      this.insightSessions = null;
      this.insightSessionsError = "";
      this.updateInsightsUrl({ insightId: null });
      this.loadInsights();
    },

    setInsightCategory(category) {
      if (this.insightCategory === category) return;
      this.insightCategory = category;
      this.onInsightFilterChange();
    },

    isInsightExpanded(id) {
      return !!this.expandedInsights[id];
    },

    toggleInsight(id) {
      this.expandedInsights = { ...this.expandedInsights, [id]: !this.expandedInsights[id] };
    },

    formatInsightMetric(value, finding) {
      const v = Number(value || 0);
      const percentTypes = [
        "token_concentration",
        "expenditure_concentration",
        "recurring_tool_errors",
        "multi_model_session_growth",
        "source_usage_share_change",
        "incomplete_source_telemetry",
        "model_usage_share_change",
        "errors_per_tool_call_change",
      ];
      if (percentTypes.includes(finding.insight_type)) return v.toFixed(finding.insight_type === "errors_per_tool_call_change" ? 2 : 1) + "%";
      if (finding.insight_type === "tokens_per_session_change") return formatCompact(v);
      if (finding.insight_type === "tool_calls_per_session_change") return v.toFixed(1);
      if (finding.insight_type === "session_activity_change") return v.toFixed(2);
      return Number.isInteger(v) ? formatNumber(v) : v.toFixed(2);
    },

    formatBreakdownValue(value, finding) {
      if (value === null || value === undefined) return "—";
      const v = Number(value || 0);
      const percentTypes = [
        "token_concentration",
        "expenditure_concentration",
        "recurring_tool_errors",
        "multi_model_session_growth",
        "source_usage_share_change",
        "incomplete_source_telemetry",
        "model_usage_share_change",
        "errors_per_tool_call_change",
      ];
      if (percentTypes.includes(finding.insight_type)) {
        return v.toFixed(finding.insight_type === "errors_per_tool_call_change" ? 2 : 1) + "%";
      }
      if (finding.insight_type === "tokens_per_session_change") return formatCompact(v);
      if (finding.insight_type === "session_activity_change") return v.toFixed(2);
      if (finding.insight_type === "tool_calls_per_session_change") return v.toFixed(1);
      return Number.isInteger(v) ? formatNumber(v) : v.toFixed(2);
    },

    formatBreakdownChange(row, finding) {
      if (row.change_percent === null || row.change_percent === undefined) return "—";
      const v = Number(row.change_percent || 0);
      const sign = v > 0 ? "+" : v < 0 ? "−" : "";
      const ppTypes = ["source_usage_share_change", "model_usage_share_change", "multi_model_session_growth"];
      if (ppTypes.includes(finding.insight_type)) return `${sign}${Math.abs(v).toFixed(1)} pp`;
      return `${sign}${Math.abs(v).toFixed(1)}%`;
    },

    insightMetricLine(finding) {
      const parts = [];
      if (finding.metric_value !== null && finding.metric_value !== undefined) {
        parts.push("Metric " + this.formatInsightMetric(finding.metric_value, finding));
      }
      if (finding.baseline_value !== null && finding.baseline_value !== undefined) {
        parts.push(
          Number(finding.baseline_value) === Number(finding.eligible_population)
            ? this.insightBaselineText(finding)
            : "baseline " + this.formatInsightMetric(finding.baseline_value, finding)
        );
      }
      parts.push(`${formatNumber(finding.sample_size)} sample · ${formatNumber(finding.eligible_population)} eligible`);
      if (finding.coverage !== null && finding.coverage !== undefined) {
        parts.push("coverage " + Math.round(Number(finding.coverage) * 100) + "%");
      }
      return parts.join(" · ");
    },

    insightScopeLabel(finding) {
      if (finding.is_global) return "Global";
      if (finding.scope === "project+source") return "Project + source";
      if (finding.scope === "project") return "Project";
      if (finding.scope === "source") return "Source";
      return "All indexed";
    },

    insightPeriodLabel(finding) {
      if (!finding.period_start && !finding.period_end) return "All recorded dates";
      return `${finding.period_start || "…"} → ${finding.period_end || "…"}`;
    },

    insightComparisonLabel(finding) {
      if (!finding.comparison_from && !finding.comparison_to) return "None";
      return `${finding.comparison_from || "…"} → ${finding.comparison_to || "…"}`;
    },

    openInsightDetail(id) {
      this.selectedInsightId = id;
      this.insightDetail = null;
      this.insightDetailError = "";
      this.insightSessions = null;
      this.insightSessionsError = "";
      this.insightDetailTab = "supporting";
      this.navigate(this.insightsHash({ insightId: id }));
    },

    closeInsightDetail() {
      this.selectedInsightId = null;
      this.insightDetail = null;
      this.insightDetailError = "";
      this.insightSessions = null;
      this.updateInsightsUrlAfterClose();
    },

    updateInsightsUrlAfterClose() {
      this.updateInsightsUrl({ insightId: null, replace: true });
    },

    async loadInsightDetail(id, options = {}) {
      const token = ++insightDetailReq;
      this.insightDetailLoading = true;
      this.insightDetailError = "";
      try {
        const data = await fetchJson(`/api/insights/${encodeURIComponent(id)}`);
        if (token !== insightDetailReq) return;
        if (this.selectedInsightId !== id) return;
        this.insightDetail = data;
        const tab = options.tab || "supporting";
        this.insightDetailTab = tab;
        if (options.from !== undefined || options.to !== undefined) {
          this.insightSessionsFrom = options.from || "";
          this.insightSessionsTo = options.to || "";
        } else {
          const defaults = this.insightTabDefaultRange(tab);
          this.insightSessionsFrom = defaults.from;
          this.insightSessionsTo = defaults.to;
        }
        if (tab === "methodology") {
          insightSessionsReq++;
          this.insightSessions = null;
          this.insightSessionsError = "";
          this.insightSessionsLoading = false;
        } else {
          this.loadInsightSessions();
        }
      } catch (err) {
        if (token !== insightDetailReq) return;
        this.insightDetail = null;
        this.insightDetailError = err.message === "Insight not found" ? "Insight not found. It may have been recomputed after a scan." : "Could not load insight: " + err.message;
      } finally {
        if (token === insightDetailReq) this.insightDetailLoading = false;
      }
    },

    insightTabDefaultRange(kind) {
      if (!this.insightDetail) return { from: "", to: "" };
      if (kind === "comparison") {
        return { from: this.insightDetail.comparison_from || "", to: this.insightDetail.comparison_to || "" };
      }
      return { from: this.insightDetail.period_start || "", to: this.insightDetail.period_end || "" };
    },

    selectInsightTab(kind, force = false) {
      if (!force && this.insightDetailTab === kind && this.insightSessions && this.insightSessions.kind === kind) return;
      this.insightDetailTab = kind;
      const defaults = this.insightTabDefaultRange(kind);
      this.insightSessionsFrom = defaults.from;
      this.insightSessionsTo = defaults.to;
      this.updateInsightsUrl({ insightId: this.selectedInsightId, replace: true });
      if (kind === "methodology") {
        insightSessionsReq++;
        this.insightSessions = null;
        this.insightSessionsError = "";
        this.insightSessionsLoading = false;
        return;
      }
      this.loadInsightSessions();
    },

    async loadInsightSessions() {
      const id = this.selectedInsightId;
      const kind = this.insightDetailTab;
      if (!id || kind === "methodology") return;
      const token = ++insightSessionsReq;
      this.insightSessionsLoading = true;
      this.insightSessionsError = "";
      const params = new URLSearchParams({ kind, limit: "50", offset: "0" });
      if (this.insightSessionsFrom) params.set("from", this.insightSessionsFrom);
      if (this.insightSessionsTo) params.set("to", this.insightSessionsTo);
      try {
        const data = await fetchJson(`/api/insights/${encodeURIComponent(id)}/sessions?` + params.toString());
        if (token !== insightSessionsReq) return;
        this.insightSessions = data;
      } catch (err) {
        if (token !== insightSessionsReq) return;
        this.insightSessions = null;
        this.insightSessionsError = "Could not load sessions: " + err.message;
      } finally {
        if (token === insightSessionsReq) this.insightSessionsLoading = false;
      }
    },

    applyInsightSessionRange() {
      this.updateInsightsUrl({ insightId: this.selectedInsightId, replace: true });
      this.loadInsightSessions();
    },

    resetInsightSessionRange() {
      const defaults = this.insightTabDefaultRange(this.insightDetailTab);
      this.insightSessionsFrom = defaults.from;
      this.insightSessionsTo = defaults.to;
      this.updateInsightsUrl({ insightId: this.selectedInsightId, replace: true });
      this.loadInsightSessions();
    },

    openInsightSession(sessionId) {
      if (!sessionId) return;
      const params = new URLSearchParams();
      const finding = this.insightDetail;
      if (finding?.scope_project_id) params.set("project", String(finding.scope_project_id));
      if (finding?.scope_source) params.set("source", finding.scope_source);
      if (this.insightSessionsFrom) params.set("from", this.insightSessionsFrom);
      if (this.insightSessionsTo) params.set("to", this.insightSessionsTo);
      params.set("return", this.insightsHash({ insightId: this.selectedInsightId }));
      this.closeMobileSidebar();
      this.navigate("#/sessions/" + encodeURIComponent(sessionId) + "?" + params.toString());
    },

    inspectInsight(finding) {
      this.openInsightDetail(finding.id);
    },

    evidenceLabel(ref) {
      let base = "";
      if (ref.session_id) base = "Session " + ref.session_id;
      else if (ref.project_id) {
        const p = this.projects.find((x) => x.id === ref.project_id);
        base = "Project " + (p ? p.name : "#" + ref.project_id);
      } else if (ref.source) base = "Source " + this.sourceLabel(ref.source);
      else if (ref.model) base = "Model " + ref.model;
      return ref.note ? base + " — " + ref.note : base;
    },

    openEvidenceRef(ref, finding = null) {
      const inOpportunities =
        this.view === "activity" && this.activityTab === "insights" && this.insightsSection === "opportunities";
      const returnHash = finding
        ? this.insightsHash({ insightId: this.selectedInsightId })
        : inOpportunities
          ? this.opportunitiesHash()
          : "";
      const params = new URLSearchParams();
      if (finding?.scope_source) params.set("source", finding.scope_source);
      if (finding?.scope_project_id) params.set("project", String(finding.scope_project_id));
      if (returnHash) params.set("return", returnHash);
      if (ref.session_id) {
        if (finding) {
          const q = params.toString();
          this.closeMobileSidebar();
          this.navigate("#/sessions/" + encodeURIComponent(ref.session_id) + (q ? "?" + q : ""));
        } else {
          this.jumpToSession(ref.session_id);
        }
      } else if (ref.project_id) {
        const qp = new URLSearchParams();
        qp.set("project", String(ref.project_id));
        if (returnHash) qp.set("return", returnHash);
        this.navigate("#/sessions?" + qp.toString());
      } else if (ref.source) {
        const qp = new URLSearchParams();
        qp.set("source", ref.source);
        if (returnHash) qp.set("return", returnHash);
        this.navigate("#/sessions?" + qp.toString());
      } else if (ref.model) {
        this.navigate("#/evolution");
      }
    },

    opportunitiesHash({ id, section = this.opportunitySection } = {}) {
      const selected = id === undefined ? this.selectedOpportunityId : id;
      const params = dateRangeParamsFromState(this.dateRange);
      if (this.opportunityProjectId) params.set("project_id", String(this.opportunityProjectId));
      if (this.opportunitySource) params.set("source", this.opportunitySource);
      if (section && section !== "all") params.set("section", section);
      if (selected) params.set("id", selected);
      const q = params.toString();
      return "#/opportunities" + (q ? "?" + q : "");
    },

    async loadOpportunities() {
      const token = ++opportunitiesReq;
      this.opportunitiesLoading = true;
      this.opportunitiesError = "";
      const params = dateRangeParamsFromState(this.dateRange);
      if (this.opportunityProjectId) params.set("project_id", String(this.opportunityProjectId));
      if (this.opportunitySource) params.set("source", this.opportunitySource);
      try {
        const data = await this.cachedApiJson("/api/opportunities", params, () => this.loadOpportunities());
        if (token !== opportunitiesReq) return;
        this.opportunities = data;
        const sections = data.sections || [];
        if (this.opportunitySection !== "all" && !sections.some((s) => s.key === this.opportunitySection)) {
          this.opportunitySection = "all";
        }
        if (this.selectedOpportunityId && !(data.opportunities || []).some((o) => o.id === this.selectedOpportunityId)) {
          this.selectedOpportunityId = null;
        }
        this.ensureOpportunitySelection();
      } catch (err) {
        if (token !== opportunitiesReq) return;
        this.opportunitiesError = "Could not load opportunities: " + err.message;
      } finally {
        if (token === opportunitiesReq) this.opportunitiesLoading = false;
      }
    },

    visibleOpportunities() {
      const list = this.opportunities?.opportunities || [];
      if (this.opportunitySection === "all") return list;
      return list.filter((o) => o.section === this.opportunitySection);
    },

    selectedOpportunity() {
      const list = this.opportunities?.opportunities || [];
      return list.find((o) => o.id === this.selectedOpportunityId) || null;
    },

    ensureOpportunitySelection() {
      const visible = this.visibleOpportunities();
      if (this.selectedOpportunityId && visible.some((o) => o.id === this.selectedOpportunityId)) return;
      const next = visible.length ? visible[0].id : null;
      this.selectedOpportunityId = next;
      if (history.replaceState) history.replaceState(null, "", this.opportunitiesHash({ id: next }));
    },

    setOpportunitySection(key) {
      if (this.opportunitySection === key) return;
      this.opportunitySection = key;
      this.ensureOpportunitySelection();
      if (history.replaceState) history.replaceState(null, "", this.opportunitiesHash());
    },

    selectOpportunity(id) {
      if (this.selectedOpportunityId === id) return;
      this.selectedOpportunityId = id;
      if (history.replaceState) history.replaceState(null, "", this.opportunitiesHash());
    },

    onOpportunityFilterChange() {
      this.selectedOpportunityId = null;
      this.loadOpportunities();
    },

    openOpportunitySession(ev) {
      if (!ev || !ev.session_id) return;
      const opp = this.selectedOpportunity();
      const params = new URLSearchParams();
      const projectId = ev.project_id || opp?.project_id || null;
      if (projectId) params.set("project", String(projectId));
      if (ev.source) params.set("source", ev.source);
      params.set("return", this.opportunitiesHash());
      this.closeMobileSidebar();
      this.navigate("#/sessions/" + encodeURIComponent(ev.session_id) + "?" + params.toString());
    },

    // ---- Semantic intelligence (real /api/semantic/* endpoints) ----

    semanticSelectionSpec() {
      const type = this.semanticSelectionType;
      if (type === "recent") {
        const from = this.semanticFrom || null;
        const to = this.semanticTo || null;
        if (!from && !to) return { type: "recent", from: null, to: null, days: Number(this.semanticDays) || 30 };
        return { type: "recent", from, to, days: null };
      }
      if (type === "high_value") {
        return {
          type: "high_value",
          limit: Number(this.semanticLimit) || null,
          min_tool_calls: this.semanticMinToolCalls === "" ? null : Number(this.semanticMinToolCalls),
          min_errors: this.semanticMinErrors === "" ? null : Number(this.semanticMinErrors),
          min_cost_usd: this.semanticMinCost === "" ? null : Number(this.semanticMinCost),
        };
      }
      if (type === "historical") {
        return { type: "historical", before: this.semanticBefore || null, limit: Number(this.semanticLimit) || null };
      }
      if (type === "representative_sample") {
        return { type: "representative_sample", limit: Number(this.semanticLimit) || null };
      }
      return { type: "all" };
    },

    semanticAnalysisRequest(preview) {
      return {
        selection: this.semanticSelectionSpec(),
        preview: !!preview,
        max_tasks: null,
        force_reanalyze: false,
      };
    },

    async loadSemanticStatus() {
      const token = ++semanticReq;
      this.semanticLoading = true;
      this.semanticError = "";
      try {
        const data = await fetchJson("/api/semantic/status");
        if (token !== semanticReq) return;
        this.semanticStatus = data;
      } catch (err) {
        if (token !== semanticReq) return;
        this.semanticError = "Could not load semantic status: " + err.message;
      } finally {
        if (token === semanticReq) this.semanticLoading = false;
      }
    },

    setSemanticTab(tab) {
      this.semanticTab = tab;
      if (tab === "tasks" && !this.semanticTasks.length && !this.semanticTasksLoading) this.loadSemanticTasks();
      if (tab === "jobs" && !this.semanticJobs.length && !this.semanticJobsLoading) this.loadSemanticJobs();
      if (tab === "findings" && !this.semanticFindings.length && !this.semanticFindingsLoading) this.loadSemanticFindings();
    },

    async runSemanticPreview() {
      this.semanticPreviewLoading = true;
      this.semanticPreviewError = "";
      try {
        const data = await fetchJson("/api/semantic/preview", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(this.semanticAnalysisRequest(true)),
        });
        this.semanticPreview = data;
        await this.loadSemanticTasks();
      } catch (err) {
        this.semanticPreviewError = "Could not prepare preview: " + err.message;
        this.semanticPreview = null;
      } finally {
        this.semanticPreviewLoading = false;
      }
    },

    async loadSemanticTasks() {
      this.semanticTasksLoading = true;
      this.semanticTasksError = "";
      try {
        const params = new URLSearchParams({ limit: "200" });
        this.semanticTasks = await fetchJson("/api/semantic/tasks?" + params.toString());
      } catch (err) {
        this.semanticTasksError = "Could not load task inventory: " + err.message;
        this.semanticTasks = [];
      } finally {
        this.semanticTasksLoading = false;
      }
    },

    async rebuildSemanticTasks() {
      if (this.semanticRebuildBusy) return;
      this.semanticRebuildBusy = true;
      this.semanticError = "";
      try {
        const data = await fetchJson("/api/semantic/tasks/rebuild", { method: "POST" });
        await Promise.all([this.loadSemanticTasks(), this.loadSemanticStatus()]);
        this.semanticError = "";
        this.semanticNotice = "Rebuilt task inventory: " + pluralize(data.extracted_tasks ?? 0, "task") + " extracted.";
      } catch (err) {
        this.semanticError = "Rebuild failed: " + err.message;
      } finally {
        this.semanticRebuildBusy = false;
      }
    },

    async loadSemanticTaskOutbound(taskKey) {
      if (!taskKey) return;
      if (this.semanticTaskOutboundKey === taskKey && this.semanticTaskOutbound) {
        this.semanticTaskOutbound = null;
        this.semanticTaskOutboundKey = "";
        return;
      }
      this.semanticTaskOutboundKey = taskKey;
      this.semanticTaskOutboundLoading = true;
      this.semanticTaskOutboundError = "";
      try {
        this.semanticTaskOutbound = await fetchJson("/api/semantic/tasks/" + encodeURIComponent(taskKey) + "/preview");
      } catch (err) {
        this.semanticTaskOutbound = null;
        this.semanticTaskOutboundError = "Could not load outbound preview: " + err.message;
      } finally {
        this.semanticTaskOutboundLoading = false;
      }
    },

    async loadSemanticJobs() {
      this.semanticJobsLoading = true;
      this.semanticJobsError = "";
      try {
        this.semanticJobs = await fetchJson("/api/semantic/jobs?limit=10");
      } catch (err) {
        this.semanticJobsError = "Could not load jobs: " + err.message;
        this.semanticJobs = [];
      } finally {
        this.semanticJobsLoading = false;
      }
    },

    async startSemanticJob() {
      if (this.semanticStartBusy) return;
      this.semanticStartBusy = true;
      this.semanticStartError = "";
      try {
        const data = await fetchJson("/api/semantic/jobs", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(this.semanticAnalysisRequest(false)),
        });
        this.semanticActiveJob = { id: data.job_id, status: data.status || "accepted" };
        this.setSemanticTab("jobs");
        await this.loadSemanticJobs();
        this.pollSemanticJob();
      } catch (err) {
        this.semanticStartError = err.message;
      } finally {
        this.semanticStartBusy = false;
      }
    },

    pollSemanticJob() {
      if (semanticJobTimer) clearInterval(semanticJobTimer);
      semanticJobTimer = setInterval(async () => {
        const jobId = this.semanticActiveJob?.id;
        if (!jobId) {
          if (semanticJobTimer) clearInterval(semanticJobTimer);
          semanticJobTimer = null;
          return;
        }
        try {
          const job = await fetchJson("/api/semantic/jobs/" + encodeURIComponent(jobId));
          this.semanticActiveJob = job;
          if (!["running", "queued"].includes(job.status)) {
            if (semanticJobTimer) clearInterval(semanticJobTimer);
            semanticJobTimer = null;
            await this.loadSemanticJobs();
            await this.loadSemanticStatus();
            if (this.semanticTab === "findings") await this.loadSemanticFindings();
          }
        } catch {
          if (semanticJobTimer) clearInterval(semanticJobTimer);
          semanticJobTimer = null;
        }
      }, 1200);
    },

    async selectSemanticJob(jobId) {
      if (!jobId) return;
      try {
        this.semanticActiveJob = await fetchJson("/api/semantic/jobs/" + encodeURIComponent(jobId));
        if (["running", "queued"].includes(this.semanticActiveJob.status)) this.pollSemanticJob();
      } catch (err) {
        this.semanticJobsError = "Could not load job: " + err.message;
      }
    },

    async semanticJobAction(action) {
      const jobId = this.semanticActiveJob?.id;
      if (!jobId || !["cancel", "resume", "retry"].includes(action)) return;
      try {
        await fetchJson("/api/semantic/jobs/" + encodeURIComponent(jobId) + "/" + action, { method: "POST" });
        await this.selectSemanticJob(jobId);
        await this.loadSemanticJobs();
      } catch (err) {
        this.semanticJobsError = "Job action failed: " + err.message;
      }
    },

    async loadSemanticFindings() {
      this.semanticFindingsLoading = true;
      this.semanticFindingsError = "";
      try {
        this.semanticFindings = await fetchJson("/api/semantic/findings");
      } catch (err) {
        this.semanticFindingsError = "Could not load findings: " + err.message;
        this.semanticFindings = [];
      } finally {
        this.semanticFindingsLoading = false;
      }
    },

    async aggregateSemanticFindings() {
      if (this.semanticFindingsBusy) return;
      this.semanticFindingsBusy = true;
      this.semanticFindingsError = "";
      try {
        await fetchJson("/api/semantic/findings/aggregate", { method: "POST" });
        await this.loadSemanticFindings();
      } catch (err) {
        this.semanticFindingsError = "Aggregation failed: " + err.message;
      } finally {
        this.semanticFindingsBusy = false;
      }
    },

    async runSemanticDemo() {
      if (this.semanticDemoBusy) return;
      this.semanticDemoBusy = true;
      this.semanticDemoError = "";
      try {
        this.semanticDemo = await fetchJson("/api/semantic/demo", { method: "POST" });
      } catch (err) {
        this.semanticDemoError = "Demo failed: " + err.message;
      } finally {
        this.semanticDemoBusy = false;
      }
    },

    semanticObservedFindings() {
      return (this.semanticFindings || []).filter((f) => f.classification === "observed");
    },

    semanticInferredFindings() {
      return (this.semanticFindings || []).filter((f) => f.classification !== "observed");
    },

    // ---- Workbench action links ----

    insightActionProjectId(finding) {
      if (!finding) return null;
      if (finding.scope_project_id) return finding.scope_project_id;
      const ref = (finding.evidence || []).find((r) => r.project_id);
      return ref ? ref.project_id : null;
    },

    insightActionSessionId(finding) {
      if (!finding) return null;
      const ref = (finding.evidence || []).find((r) => r.session_id);
      return ref ? ref.session_id : null;
    },

    insightWorkbenchSessions() {
      return (this.insightSessions?.sessions || []).slice(0, 1).map((s) => s.id);
    },

    sessionProjectId() {
      if (this.sessionFilter.projectId) return this.sessionFilter.projectId;
      const name = this.selectedSession?.session?.project_name;
      if (!name) return null;
      const p = this.projects.find((x) => x.name === name);
      return p ? p.id : null;
    },

    openOptimizerForProject(projectId, artifact) {
      this.closeMobileSidebar();
      const params = new URLSearchParams();
      if (projectId) params.set("project_id", String(projectId));
      if (artifact) {
        const tab = this.optimizerTabForArtifact(artifact);
        if (tab !== "context") params.set("tab", tab);
        params.set("artifact", artifact);
      }
      const q = params.toString();
      this.navigate("#/optimizer" + (q ? "?" + q : ""));
    },

    openBenchmarkFromSession(sessionId) {
      this.closeMobileSidebar();
      const params = new URLSearchParams({ tab: "create", mode: "session" });
      if (sessionId) params.set("session", sessionId);
      this.navigate("#/benchmarks?" + params.toString());
    },

    openEnvironmentLab(projectId) {
      this.closeMobileSidebar();
      const params = new URLSearchParams();
      if (projectId) params.set("project_id", String(projectId));
      const q = params.toString();
      this.navigate("#/environments" + (q ? "?" + q : ""));
    },

    // ---- Optimizer workspace ----

    optimizerTabForArtifact(type) {
      if (type === "handoff_md") return "handoffs";
      return "instructions";
    },

    clearOptimizerRecommendationNotice() {
      if (String(this.optimizerNotice || "").startsWith("Selected recommendation:")) {
        this.optimizerNotice = "";
        this.optimizerNoticeError = false;
      }
    },

    defaultArtifactForTab(tab) {
      if (tab === "context") return "repo_map";
      if (tab === "handoffs") return "handoff_md";
      return "agents_md";
    },

    optimizerHash({ projectId = this.optimizerProjectId, tab = this.optimizerTab, artifact = this.optimizerArtifactType, detailId = null } = {}) {
      const params = new URLSearchParams();
      if (projectId) params.set("project_id", String(projectId));
      if (tab && tab !== "context") params.set("tab", tab);
      if (artifact && tab !== "history") params.set("artifact", artifact);
      if (detailId) params.set("detail", String(detailId));
      const q = params.toString();
      return "#/optimizer" + (q ? "?" + q : "");
    },

    setOptimizerProjectFromSelect() {
      this.optimizerDetail = null;
      this.optimizerNotice = "";
      this.navigate(this.optimizerHash());
    },

    setOptimizerTab(tab) {
      if (!["context", "instructions", "handoffs", "history"].includes(tab)) return;
      this.clearOptimizerRecommendationNotice();
      this.optimizerTab = tab;
      if (tab !== "history") this.optimizerArtifactType = this.defaultArtifactForTab(tab);
      this.navigate(this.optimizerHash({ tab, artifact: this.optimizerArtifactType }));
    },

    setOptimizerArtifactType(type) {
      this.clearOptimizerRecommendationNotice();
      this.optimizerArtifactType = type;
      if (this.optimizerTab !== "history") {
        this.optimizerTab = this.optimizerTabForArtifact(type);
      }
      this.navigate(this.optimizerHash({ tab: this.optimizerTab, artifact: type }));
    },

    applyOptimizerRecommendation(rec) {
      if (!rec) return;
      const type = rec.artifact_type || this.optimizerArtifactType;
      this.optimizerArtifactType = type;
      if (rec.recommended_token_budget && ["compact", "standard", "detailed"].includes(rec.recommended_token_budget)) {
        this.optimizerBudget = rec.recommended_token_budget;
      }
      this.optimizerTab = this.optimizerTabForArtifact(type);
      if (this.optimizerTab === "history" || this.optimizerTab === "context") this.optimizerTab = "instructions";
      this.optimizerNotice = "Selected recommendation: " + rec.title + ". Review the budget and select Generate.";
      this.optimizerNoticeError = false;
      this.navigate(this.optimizerHash({ tab: this.optimizerTab, artifact: this.optimizerArtifactType }));
    },

    async loadOptimizer() {
      if (!this.projectsLoaded && !this.projectsLoading) await this.loadProjects();
      if (!this.optimizerProjectId && this.projects.length) {
        this.optimizerProjectId = this.projects[0].id;
      }
      if (!this.optimizerProjectId) return;
      await Promise.all([this.loadOptimizerAnalysis(), this.loadOptimizerArtifacts()]);
      if (this.optimizerRequestedArtifactId) {
        const requested = this.optimizerRequestedArtifactId;
        this.optimizerRequestedArtifactId = null;
        await this.loadOptimizerArtifact(requested);
      } else if (this.optimizerTab === "history" && this.optimizerArtifacts.length && !this.optimizerDetail) {
        await this.loadOptimizerArtifact(this.optimizerArtifacts[0].id);
      }
    },

    async loadOptimizerAnalysis() {
      if (!this.optimizerProjectId) return;
      this.optimizerAnalysisLoading = true;
      this.optimizerAnalysisError = "";
      try {
        this.optimizerAnalysis = await fetchJson("/api/optimizer/projects/" + this.optimizerProjectId);
      } catch (err) {
        this.optimizerAnalysis = null;
        this.optimizerAnalysisError = "Could not analyze project: " + err.message;
      } finally {
        this.optimizerAnalysisLoading = false;
      }
    },

    async loadOptimizerArtifacts() {
      this.optimizerArtifactsLoading = true;
      this.optimizerArtifactsError = "";
      try {
        const params = new URLSearchParams({ limit: "50" });
        if (this.optimizerProjectId) params.set("project_id", String(this.optimizerProjectId));
        this.optimizerArtifacts = await fetchJson("/api/optimizer/artifacts?" + params.toString());
      } catch (err) {
        this.optimizerArtifacts = [];
        this.optimizerArtifactsError = "Could not load artifacts: " + err.message;
      } finally {
        this.optimizerArtifactsLoading = false;
      }
    },

    async draftFromProjectMemory() {
      if (!this.optimizerProjectId || this.memoryDraftBusy) return;
      this.memoryDraftBusy = true;
      this.optimizerNotice = "";
      this.optimizerNoticeError = false;
      this.memoryMachineLocal = "";
      try {
        const block = await fetchJson(
          "/api/projects/" + this.optimizerProjectId + "/memory/proposed-instructions"
        );
        this.memoryMachineLocal = block?.machine_local_prerequisites || "";
        if (!String(block?.persistent_project_markdown || "").trim()) {
          this.optimizerNotice =
            "No confirmed project memory is available to draft shared instructions yet. Confirm memory records in the project Handoff tab first.";
          this.optimizerNoticeError = true;
          return;
        }
        const detail = await fetchJson(
          "/api/projects/" + this.optimizerProjectId + "/memory/draft-instructions",
          { method: "POST" }
        );
        this.optimizerDetail = detail;
        this.optimizerArtifactType = "agents_md";
        this.optimizerTab = "instructions";
        this.optimizerNotice =
          "Drafted AGENTS.md from confirmed project memory (offline). Review the diff before applying.";
        await Promise.all([this.loadOptimizerArtifacts(), this.loadOptimizerAnalysis()]);
        this.navigate(this.optimizerHash({ tab: "instructions", artifact: "agents_md" }));
      } catch (err) {
        this.optimizerNotice = "Project memory draft failed: " + err.message;
        this.optimizerNoticeError = true;
      } finally {
        this.memoryDraftBusy = false;
      }
    },

    async generateOptimizerArtifact() {
      if (!this.optimizerProjectId || this.optimizerGenerating) return;
      this.optimizerGenerating = true;
      this.optimizerNotice = "";
      this.optimizerNoticeError = false;
      try {
        const data = await fetchJson("/api/optimizer/generate", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            project_id: Number(this.optimizerProjectId),
            artifact_type: this.optimizerArtifactType,
            token_budget: this.optimizerBudget,
            dry_run: !this.optimizerAllowCloud,
            allow_cloud: Boolean(this.optimizerAllowCloud),
          }),
        });
        this.optimizerDetail = data;
        this.optimizerTab = this.optimizerTabForArtifact(data.artifact_type);
        const mode = data.generation?.mode || "generated";
        const cacheNote = data.generation?.cache_hit ? " (cache hit)" : "";
        this.optimizerNotice = "Generated " + (data.title || data.target_path) + " via " + mode + cacheNote + ".";
        await Promise.all([this.loadOptimizerArtifacts(), this.loadOptimizerAnalysis()]);
      } catch (err) {
        this.optimizerNotice = "Generation failed: " + err.message;
        this.optimizerNoticeError = true;
      } finally {
        this.optimizerGenerating = false;
      }
    },

    async loadOptimizerArtifact(id) {
      if (!id) return;
      this.optimizerDetailLoading = true;
      this.optimizerDetailError = "";
      try {
        this.optimizerDetail = await fetchJson("/api/optimizer/artifacts/" + encodeURIComponent(id));
      } catch (err) {
        this.optimizerDetailError = "Could not load artifact: " + err.message;
      } finally {
        this.optimizerDetailLoading = false;
      }
    },

    async mutateOptimizerArtifact(action) {
      const detail = this.optimizerDetail;
      if (!detail || this.optimizerMutating) return;
      if (action === "apply" && !["draft", "reverted"].includes(detail.status)) return;
      if (action === "revert" && detail.status !== "applied") return;
      this.optimizerMutating = true;
      this.optimizerNotice = "";
      this.optimizerNoticeError = false;
      try {
        const data = await fetchJson("/api/optimizer/artifacts/" + detail.id + "/" + action, { method: "POST" });
        this.optimizerDetail = data;
        this.optimizerNotice = action === "apply"
          ? "Applied to " + data.target_path + "."
          : "Reverted " + data.target_path + " to its previous content.";
        await this.loadOptimizerArtifacts();
      } catch (err) {
        this.optimizerNotice = (action === "apply" ? "Apply failed: " : "Revert failed: ") + err.message;
        this.optimizerNoticeError = true;
      } finally {
        this.optimizerMutating = false;
      }
    },

    optimizerDiffLines() {
      const text = this.optimizerDetail?.diff_text || "";
      if (!text.trim()) return [];
      return text.split("\n").map((line) => {
        let type = "ctx";
        if (line.startsWith("diff ") || line.startsWith("index ") || line.startsWith("+++") || line.startsWith("---")) type = "meta";
        else if (line.startsWith("@@")) type = "hunk";
        else if (line.startsWith("+")) type = "add";
        else if (line.startsWith("-")) type = "del";
        let content = line;
        if (type === "add" || type === "del") content = line.slice(1);
        else if (type === "hunk") content = line.slice(1);
        else if (type === "ctx" && line.startsWith(" ")) content = line.slice(1);
        return { type, text: line, content };
      });
    },

    optimizerSplitRows() {
      const rows = [];
      let dels = [];
      let adds = [];
      const flush = () => {
        const count = Math.max(dels.length, adds.length);
        for (let i = 0; i < count; i += 1) {
          rows.push({
            kind: "row",
            left: i < dels.length ? { type: "del", text: dels[i].content } : null,
            right: i < adds.length ? { type: "add", text: adds[i].content } : null,
          });
        }
        dels = [];
        adds = [];
      };
      for (const line of this.optimizerDiffLines()) {
        if (line.type === "meta") continue;
        if (line.type === "hunk") {
          flush();
          rows.push({ kind: "hunk", text: line.text });
        } else if (line.type === "del") {
          if (adds.length) flush();
          dels.push(line);
        } else if (line.type === "add") {
          adds.push(line);
        } else {
          flush();
          rows.push({
            kind: "row",
            left: { type: "ctx", text: line.content },
            right: { type: "ctx", text: line.content },
          });
        }
      }
      flush();
      return rows;
    },

    optimizerEvidenceItems() {
      return this.optimizerDetail?.evidence?.items || [];
    },

    optimizerEvidenceById(id) {
      return this.optimizerEvidenceItems().find((item) => item.evidence_id === id) || null;
    },

    // ---- Benchmark Studio & Live Arena ----

    benchHash({ tab = this.benchTab, benchmark = this.benchSelectedId, mode = this.benchCreateMode } = {}) {
      const params = new URLSearchParams();
      if (tab === "runs") {
        params.set("tab", "runs");
      } else {
        params.set("tab", "benchmarks");
        if (tab && tab !== "library") params.set("studio", tab);
      }
      if (benchmark) params.set("benchmark", String(benchmark));
      if (tab === "create" && mode && mode !== "python") params.set("mode", mode);
      const q = params.toString();
      return "#/experiments" + (q ? "?" + q : "");
    },

    setBenchTab(tab, mode = this.benchCreateMode) {
      if (!["library", "create", "runs", "results"].includes(tab)) return;
      if (tab === "runs") {
        this.experimentsTab = "runs";
        this.benchTab = "library";
      } else {
        this.experimentsTab = "benchmarks";
        this.benchTab = tab;
      }
      this.navigate(this.benchHash({ tab, mode }));
    },

    setBenchCreateMode(mode) {
      if (!this.benchCreateModeOptions.some((m) => m.key === mode)) return;
      this.benchCreateMode = mode;
      this.benchCreateError = "";
      if (mode === "session") this.loadBenchSessionOptions();
      this.navigate(this.benchHash({ tab: "create", mode }));
    },

    async loadBenchmarks() {
      this.benchmarksLoading = true;
      this.benchmarksError = "";
      try {
        this.benchmarks = await fetchJson("/api/benchmarks");
      } catch (err) {
        this.benchmarksError = "Could not load benchmarks: " + err.message;
      } finally {
        this.benchmarksLoading = false;
      }
    },

    clearBenchmarkNotices() {
      this.benchValidateNotice = "";
      this.benchAuditNotice = "";
      this.benchAuditError = "";
      this.benchCreateNotice = "";
      this.pythonExecNotice = "";
      this.personalNotice = "";
    },

    async loadBenchmarkDetail(id) {
      if (!id) return;
      const previousId = this.benchSelectedId;
      const switching = previousId === null || previousId === undefined || String(previousId) !== String(id);
      if (switching) this.clearBenchmarkNotices();
      this.benchSelectedId = id;
      this.benchDetailLoading = true;
      this.benchDetailError = "";
      this.benchEditingTasks = false;
      this.benchTaskDrafts = {};
      try {
        this.benchDetail = await fetchJson("/api/benchmarks/" + encodeURIComponent(id));
        await this.loadBenchAudits(id);
      } catch (err) {
        this.benchDetail = null;
        this.benchDetailError = "Could not load benchmark: " + err.message;
      } finally {
        this.benchDetailLoading = false;
      }
    },

    async loadBenchAudits(id) {
      const benchmarkId = id || this.benchSelectedId;
      if (!benchmarkId) {
        this.benchAudits = [];
        return;
      }
      try {
        const audits = await fetchJson("/api/benchmarks/" + encodeURIComponent(benchmarkId) + "/audits");
        this.benchAudits = Array.isArray(audits) ? audits : [];
      } catch {
        this.benchAudits = [];
      }
    },

    async runBenchmarkAudit() {
      if (!this.benchSelectedId || this.benchAuditBusy) return;
      this.benchAuditBusy = true;
      this.benchAuditNotice = "";
      this.benchAuditError = "";
      try {
        const body = {};
        if (this.semanticStatus?.model && this.semanticStatus.model !== "unconfigured") {
          body.auditor_model = this.semanticStatus.model;
        }
        const data = await fetchJson("/api/benchmarks/" + encodeURIComponent(this.benchSelectedId) + "/audit", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(body),
        });
        this.benchAuditNotice = "Audit complete: " + pluralize(data.audited_tasks, "task") + ", " + this.fmtNum(data.downgraded_tasks) + " downgraded to draft.";
        await this.loadBenchmarkDetail(this.benchSelectedId);
        await this.loadBenchmarks();
      } catch (err) {
        this.benchAuditError = "Audit failed: " + err.message;
      } finally {
        this.benchAuditBusy = false;
      }
    },

    async loadModelAdvisor() {
      this.benchAdvisorLoading = true;
      this.benchAdvisorError = "";
      const params = new URLSearchParams();
      params.set("tasks", String(this.advisorTasks || 50));
      params.set("eval_mode", this.advisorEvalMode || "patch");
      params.set("objective", this.advisorObjective || "authoring");
      try {
        this.benchAdvisor = await this.cachedApiJson(
          "/api/benchmarks/model-advisor",
          params
        );
      } catch (err) {
        this.benchAdvisor = null;
        this.benchAdvisorError = "Could not load model advisor: " + err.message;
      } finally {
        this.benchAdvisorLoading = false;
      }
    },

    setAdvisorTasks(value) {
      this.advisorTasks = Number(value) || 50;
      this.loadModelAdvisor();
    },

    setAdvisorEvalMode(mode) {
      if (!["patch", "agentic"].includes(mode)) return;
      this.advisorEvalMode = mode;
      this.loadModelAdvisor();
    },

    setAdvisorObjective(objective) {
      if (!["authoring", "triage", "daily_driver"].includes(objective)) return;
      this.advisorObjective = objective;
      this.loadModelAdvisor();
    },

    async syncAaCatalog() {
      if (this.advisorSyncBusy) return;
      this.advisorSyncBusy = true;
      this.advisorSyncNotice = "";
      this.advisorSyncError = "";
      try {
        const data = await fetchJson("/api/benchmarks/model-advisor/sync-aa", { method: "POST" });
        this.advisorSyncNotice = "Synced " + pluralize(data.models_count, "model") + " from Artificial Analysis API v2.";
        await this.loadModelAdvisor();
      } catch (err) {
        this.advisorSyncError = "AA sync unavailable: " + err.message;
      } finally {
        this.advisorSyncBusy = false;
      }
    },

    advisorRows() {
      const adv = this.benchAdvisor;
      if (!adv) return [];
      if (this.advisorObjective === "triage") {
        return (adv.triage_recommendations || []).slice(0, 6);
      }
      if (this.advisorObjective === "daily_driver") {
        const rows = [];
        const add = (slot, rec) => {
          if (rec) rows.push({ ...rec, slot });
        };
        add("Best quality", adv.daily_driver?.best_quality);
        add("Best value", adv.daily_driver?.best_value);
        add("Lowest cost", adv.daily_driver?.lowest_cost);
        return rows;
      }
      return (adv.authoring_recommendations || []).slice(0, 6);
    },

    filteredBenchmarks() {
      const list = this.benchmarks || [];
      if (this.benchLibraryFilter === "executable") {
        return list.filter((b) => !!b.has_executable_tasks);
      }
      if (this.benchLibraryFilter === "synthetic") {
        return list.filter((b) => b.origin === "synthetic");
      }
      return list;
    },

    setBenchLibraryFilter(filter) {
      if (!["all", "executable", "synthetic"].includes(filter)) return;
      this.benchLibraryFilter = filter;
    },

    benchmarkHasExecutableTasks() {
      return (this.benchDetail?.hidden_tests || []).some((h) =>
        ["git_patch_test", "python_exec"].includes(h.verification_type)
      );
    },

    taskHiddenTest(task) {
      return (this.benchDetail?.hidden_tests || []).find((h) => h.task_id === task?.id) || null;
    },

    taskVerificationType(task) {
      return this.taskHiddenTest(task)?.verification_type || "";
    },

    taskVerificationSpec(task) {
      const hidden = this.taskHiddenTest(task);
      if (!hidden) return null;
      return this.safeJsonParse(hidden.verification_spec_json);
    },

    taskTargetFiles(task) {
      const spec = this.taskVerificationSpec(task);
      return Array.isArray(spec?.target_files) ? spec.target_files : [];
    },

    taskVerifyCmd(task) {
      const spec = this.taskVerificationSpec(task);
      return spec?.verify_cmd || "";
    },

    taskContextMode(task) {
      const spec = this.taskVerificationSpec(task);
      return spec?.context_mode || "";
    },

    taskUnverifiedWarning(task) {
      const report = this.safeJsonParse(task?.validation_report_json);
      const check = (report?.checks || []).find((c) => c.name === "environment_execution_verified");
      return check?.details || "";
    },

    auditForTask(taskId) {
      return (this.benchAudits || []).find((a) => a.task_id === taskId) || null;
    },

    auditBadgeLabel(audit) {
      if (!audit) return "";
      if (audit.leakage_risk === "high" || audit.verdict === "fail") return "High Leakage";
      if (audit.verdict === "needs_review") return "Needs Review";
      return "Audit Pass";
    },

    auditBadgeClass(audit) {
      if (!audit) return "";
      if (audit.leakage_risk === "high" || audit.verdict === "fail") return "audit-high";
      if (audit.verdict === "needs_review") return "audit-review";
      return "audit-pass";
    },

    async selectBenchmark(id, tab = null) {
      this.closeMobileSidebar();
      if (id && String(id) !== String(this.benchSelectedId)) this.clearBenchmarkNotices();
      if (id) this.leaderboardBenchmarkId = String(id);
      const nextTab = tab || (this.benchTab === "create" ? "library" : this.benchTab);
      this.navigate(this.benchHash({ tab: nextTab, benchmark: id }));
    },

    safeJsonParse(raw) {
      try {
        return JSON.parse(raw || "null");
      } catch {
        return null;
      }
    },

    benchmarkDescriptionText() {
      return cleanBenchmarkDescription(this.benchDetail?.benchmark?.description);
    },

    taskWhyGenerated(task) {
      if (!task) return null;
      const hidden = (this.benchDetail?.hidden_tests || []).find((h) => h.task_id === task.id);
      if (!hidden) return null;
      const spec = this.safeJsonParse(hidden.verification_spec_json);
      const why = spec && typeof spec === "object" ? spec.why_generated : null;
      return why && typeof why === "object" ? why : null;
    },

    benchmarkWhyGenerated() {
      const detail = this.benchDetail;
      if (!detail) return null;
      const split = splitBenchmarkDescription(detail.benchmark?.description);
      if (split.manifest && typeof split.manifest === "object") return split.manifest;
      for (const task of detail.tasks || []) {
        const why = this.taskWhyGenerated(task);
        if (why) {
          return {
            fingerprint_method: why.fingerprint_method || "deterministic",
            fingerprint_hash: why.fingerprint_hash || "",
            capability: why.capability || "",
            period: why.period || { from: null, to: null },
            requested_capability_weights: why.requested_capability_weights || {},
            realized_capability_counts: why.realized_capability_counts || {},
            stress_params: why.stress_params || {},
            evidence_summary: Array.isArray(why.evidence_summary) ? why.evidence_summary : [],
            template_version: why.template_version || "1",
            seed: why.seed ?? null,
          };
        }
      }
      return null;
    },

    whyPeriodLabel(manifest) {
      const from = manifest?.period?.from;
      const to = manifest?.period?.to;
      if (!from && !to) return "All recorded dates";
      return (from || "…") + " → " + (to || "…");
    },

    whyWeightsLabel(weights) {
      const entries = Object.entries(weights || {})
        .filter(([, value]) => Number(value) > 0)
        .sort((a, b) => Number(b[1]) - Number(a[1]));
      if (!entries.length) return "Suite type defaults";
      return entries.map(([key, value]) => key + " " + Math.round(Number(value) * 100) + "%").join(" · ");
    },

    whyCountsLabel(counts) {
      const entries = Object.entries(counts || {})
        .filter(([, value]) => Number(value) > 0)
        .sort((a, b) => Number(b[1]) - Number(a[1]));
      if (!entries.length) return "—";
      return entries.map(([key, value]) => key + " ×" + Number(value)).join(" · ");
    },

    whyEvidenceList(manifest) {
      const reasons = (Array.isArray(manifest?.evidence_summary) ? manifest.evidence_summary : [])
        .map((item) => String(item || "").trim())
        .filter(Boolean);
      const stress = manifest?.stress_params || {};
      const stressLabels = [
        ["duplicate_boost", "duplicate", "Duplicate-record stress boost active"],
        ["missing_field_boost", "missing-field", "Missing-field stress boost active"],
        ["boundary_boost", "boundary", "Boundary-condition stress boost active"],
        ["falsy_boost", "falsy", "Falsy-value stress boost active"],
      ];
      for (const [key, needle, label] of stressLabels) {
        if (stress[key] && !reasons.some((reason) => reason.toLowerCase().includes(needle))) {
          reasons.push(label);
        }
      }
      return reasons;
    },

    taskConstraints(task) {
      const value = this.safeJsonParse(task?.constraints_json);
      return Array.isArray(value) ? value : [];
    },

    taskValidationSummary(task) {
      const report = this.safeJsonParse(task?.validation_report_json);
      if (!report) return "";
      const parts = [];
      if (report.passed !== undefined) parts.push(report.passed ? "checks passed" : "checks failed");
      if (Array.isArray(report.leakage_findings) && report.leakage_findings.length) parts.push(pluralize(report.leakage_findings.length, "leakage finding"));
      if (Array.isArray(report.errors) && report.errors.length) parts.push(pluralize(report.errors.length, "error"));
      return parts.join(" · ");
    },

    taskValidationIssues(task) {
      const report = this.safeJsonParse(task?.validation_report_json);
      if (!report || typeof report !== "object") return [];
      const issues = [];
      const seen = new Set();
      const add = (text) => {
        const value = String(text || "").trim();
        if (!value || seen.has(value)) return;
        seen.add(value);
        issues.push(value);
      };
      if (Array.isArray(report.errors)) {
        for (const err of report.errors) add(err);
      }
      if (Array.isArray(report.checks)) {
        for (const check of report.checks) {
          if (!check || check.passed !== false) continue;
          const name = String(check.name || "check");
          const details = String(check.details || "").trim();
          add(details ? name + ": " + details : name + " failed");
        }
      }
      if (Array.isArray(report.leakage_findings)) {
        for (const finding of report.leakage_findings) add("Leakage: " + finding);
      }
      return issues;
    },

    benchmarkNeedsExecutionCheck() {
      const detail = this.benchDetail;
      if (detail && Number(detail.benchmark?.id) === Number(this.benchSelectedId)) {
        if (
          detail.benchmark?.is_executable ||
          String(detail.benchmark?.verification_type || "").toLowerCase() === "python_exec"
        ) {
          return true;
        }
        const hidden = detail.hidden_tests || [];
        if (hidden.some((h) => String(h?.verification_type || "").toLowerCase() === "python_exec")) return true;
        const tasks = detail.tasks || [];
        if (
          tasks.some((t) =>
            t?.is_executable === true ||
            String(t?.verification_type || "").toLowerCase() === "python_exec" ||
            String(this.taskVerificationType(t) || "").toLowerCase() === "python_exec"
          )
        ) {
          return true;
        }
      }
      const summary = (this.benchmarks || []).find((b) => Number(b.id) === Number(this.benchSelectedId));
      return Boolean(
        summary?.is_executable ||
        String(summary?.verification_type || "").toLowerCase() === "python_exec"
      );
    },

    validationBadgeClass(status) {
      if (status === "validated") return "validation-validated";
      if (status === "failed_validation") return "validation-failed";
      return "validation-draft";
    },

    validationLabel(status) {
      if (status === "validated") return "Validated";
      if (status === "failed_validation") return "Failed validation";
      return "Draft";
    },

    initBenchTaskDrafts() {
      const drafts = {};
      for (const task of (this.benchDetail?.tasks || [])) {
        drafts[task.id] = {
          title: task.title,
          category: task.category || "",
          difficulty: task.difficulty || "",
          prompt: task.prompt,
          constraints: this.taskConstraints(task).join("\n"),
        };
      }
      this.benchTaskDrafts = drafts;
    },

    toggleBenchTaskEdit() {
      if (!this.benchDetail) return;
      if (!this.benchEditingTasks) this.initBenchTaskDrafts();
      this.benchEditingTasks = !this.benchEditingTasks;
      this.benchValidateNotice = "";
    },

    async saveBenchTaskEdits() {
      if (!this.benchDetail || this.benchSaveBusy) return;
      this.benchSaveBusy = true;
      this.benchValidateNotice = "";
      try {
        const detail = this.benchDetail;
        const tasks = detail.tasks.map((t) => {
          const draft = this.benchTaskDrafts[t.id] || {};
          const constraints = String(draft.constraints || "").split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
          return {
            task_ref: String(t.id),
            title: String(draft.title || t.title),
            category: String(draft.category || "").trim() || null,
            difficulty: String(draft.difficulty || "").trim() || null,
            origin: t.origin || detail.benchmark.origin,
            source_session_id: t.source_session_id || null,
            prompt: String(draft.prompt || t.prompt),
            starter_code: t.starter_code || null,
            constraints,
          };
        });
        const hiddenTests = detail.tasks.map((t) => {
          const hidden = (detail.hidden_tests || []).find((h) => h.task_id === t.id);
          if (!hidden) return null;
          return {
            task_ref: String(t.id),
            verification_type: hidden.verification_type,
            verification_spec: this.safeJsonParse(hidden.verification_spec_json) || {},
            reference_solution: hidden.reference_solution || null,
            validation_status: t.validation_status || null,
            validation_report: this.safeJsonParse(t.validation_report_json),
          };
        }).filter(Boolean);
        const payload = {
          format: "palinex-benchmark-v1",
          benchmark: {
            name: detail.benchmark.name,
            description: detail.benchmark.description || null,
            version: detail.benchmark.version || "1",
            origin: detail.benchmark.origin || "imported",
            language: detail.benchmark.language || null,
          },
          tasks,
          hidden_tests: hiddenTests,
        };
        const result = await fetchJson("/api/benchmarks/import", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ content: JSON.stringify(payload), format: "json" }),
        });
        const newId = result.benchmark?.benchmark?.id;
        this.benchEditingTasks = false;
        if (newId) {
          await this.loadBenchmarks();
          await this.loadBenchmarkDetail(newId);
          this.benchValidateNotice = "Saved edits as new benchmark #" + newId + " (" + result.imported_tasks + " tasks).";
          if (history.replaceState) history.replaceState(null, "", this.benchHash({ tab: "library", benchmark: newId }));
        }
      } catch (err) {
        this.benchValidateNotice = "Save failed: " + err.message;
      } finally {
        this.benchSaveBusy = false;
      }
    },

    async validateBenchmark() {
      if (!this.benchSelectedId || this.benchValidateBusy) return;
      // The check runs the code in the task set, which can come from a file.
      if (this.benchmarkNeedsExecutionCheck() && !this.benchAllowLocalExec) {
        this.execConfirmThen = "validateBenchmark";
        this.execConfirmOpen = true;
        return;
      }
      this.benchValidateBusy = true;
      this.benchValidateNotice = "";
      try {
        const options = { method: "POST" };
        if (this.benchmarkNeedsExecutionCheck()) {
          options.headers = { "Content-Type": "application/json" };
          options.body = JSON.stringify({ run_execution_check: true });
        }
        const data = await fetchJson("/api/benchmarks/" + encodeURIComponent(this.benchSelectedId) + "/validate", options);
        this.benchValidateNotice = "Validation complete: " + data.validated + " validated, " + data.failed_validation + " failed.";
        await this.loadBenchmarkDetail(this.benchSelectedId);
        await this.loadBenchmarks();
      } catch (err) {
        this.benchValidateNotice = "Validation failed: " + err.message;
      } finally {
        this.benchValidateBusy = false;
      }
    },

    async loadBenchSessionOptions() {
      if (this.benchCreateSessionOptions.length || this.benchCreateSessionsLoading) return;
      this.benchCreateSessionsLoading = true;
      try {
        const rows = await fetchJson("/api/sessions?limit=100");
        this.benchCreateSessionOptions = Array.isArray(rows) ? rows : [];
      } catch {
        this.benchCreateSessionOptions = [];
      } finally {
        this.benchCreateSessionsLoading = false;
      }
    },

    async createBenchmarkFromDescription() {
      if (this.benchCreateBusy) return;
      this.benchCreateBusy = true;
      this.benchCreateError = "";
      this.benchCreateNotice = "";
      try {
        const body = {
          description: this.benchCreateDescription,
        };
        if (this.benchCreateName.trim()) body.name = this.benchCreateName.trim();
        if (Number(this.benchCreateCount) > 0) body.count = Number(this.benchCreateCount);
        if (this.benchCreateDifficulty.trim()) body.difficulty = this.benchCreateDifficulty.trim();
        if (this.benchCreateLanguage.trim()) body.language = this.benchCreateLanguage.trim();
        if (this.benchCreateCategory.trim()) body.category = this.benchCreateCategory.trim();
        const data = await fetchJson("/api/benchmarks/generate-nl", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(body),
        });
        await this.finishBenchmarkCreation(data);
      } catch (err) {
        this.benchCreateError = err.message;
      } finally {
        this.benchCreateBusy = false;
      }
    },

    async createBenchmarkFromSession() {
      if (this.benchCreateBusy) return;
      if (!this.benchCreateSessionId.trim()) {
        this.benchCreateError = "Select a session first.";
        return;
      }
      this.benchCreateBusy = true;
      this.benchCreateError = "";
      this.benchCreateNotice = "";
      try {
        const body = { session_id: this.benchCreateSessionId.trim() };
        if (this.benchCreateSessionName.trim()) body.name = this.benchCreateSessionName.trim();
        if (this.benchCreateSessionLanguage.trim()) body.language = this.benchCreateSessionLanguage.trim();
        const data = await fetchJson("/api/benchmarks/from-session", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(body),
        });
        await this.finishBenchmarkCreation(data);
      } catch (err) {
        this.benchCreateError = err.message;
      } finally {
        this.benchCreateBusy = false;
      }
    },

    async importBenchmarkFromText() {
      if (this.benchCreateBusy) return;
      if (!this.benchImportText.trim()) {
        this.benchCreateError = "Paste benchmark JSON or JSONL first.";
        return;
      }
      this.benchCreateBusy = true;
      this.benchCreateError = "";
      this.benchCreateNotice = "";
      try {
        const body = { content: this.benchImportText };
        if (this.benchImportFormat !== "auto") body.format = this.benchImportFormat;
        const data = await fetchJson("/api/benchmarks/import", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(body),
        });
        await this.finishBenchmarkCreation(data.benchmark, data.imported_tasks);
      } catch (err) {
        this.benchCreateError = err.message;
      } finally {
        this.benchCreateBusy = false;
      }
    },

    async finishBenchmarkCreation(detail, importedTasks = null) {
      const newId = detail?.benchmark?.id;
      if (!newId) throw new Error("creation response has no benchmark id");
      await this.loadBenchmarks();
      await this.loadBenchmarkDetail(newId);
      const taskCount = importedTasks !== null ? importedTasks : (detail.tasks || []).length;
      this.benchCreateNotice = "Created benchmark \"" + detail.benchmark.name + "\" with " + pluralize(taskCount, "task") + ".";
      this.experimentsTab = "benchmarks";
      this.benchTab = "library";
      if (history.replaceState) history.replaceState(null, "", this.benchHash({ tab: "library", benchmark: newId }));
    },

    sanitizeEnvironmentPrefillText(value) {
      return String(value || "")
        .replace(/\[REDACTED_REPO_ID_[^\]]*\]/gi, "repository")
        .replace(/\s+/g, " ")
        .trim();
    },

    async prefillBenchmarkFromEnvironment(envId) {
      if (!envId) return;
      this.benchCreateMode = "description";
      try {
        const manifest = await fetchJson("/api/environments/" + encodeURIComponent(envId) + "/export");
        const draft = manifest?.benchmark_task_draft || {};
        const cleanName = this.sanitizeEnvironmentPrefillText(manifest?.name || draft?.title || "Environment benchmark");
        this.benchCreateName = cleanName || "Environment benchmark";
        const objective = this.sanitizeEnvironmentPrefillText(draft.objective || manifest?.objective || "");
        const verify = this.sanitizeEnvironmentPrefillText(draft.verify_command || manifest?.verify_cmd || "");
        const language = this.sanitizeEnvironmentPrefillText(draft.language || manifest?.language || "");
        const baseCommit = this.sanitizeEnvironmentPrefillText(draft.base_commit || manifest?.base_commit || "");
        this.benchCreateLanguage = language;
        this.benchCreateDescription = [
          objective ? "Objective: " + objective : "",
          language ? "Language: " + language : "",
          verify ? "Verify command: " + verify : "",
          baseCommit ? "Base commit: " + baseCommit : "",
        ].filter(Boolean).join("\n");
        this.benchCreateNotice = "Prefilled from environment #" + envId + " (" + (manifest?.origin_label || "reconstructed") + "). Review and generate.";
      } catch (err) {
        this.benchCreateError = "Could not load environment manifest: " + err.message;
      }
    },

    async loadArenaRuns() {
      this.arenaRunsLoading = true;
      this.arenaRunsError = "";
      try {
        this.arenaRuns = await fetchJson("/api/arena/runs");
      } catch (err) {
        this.arenaRuns = [];
        this.arenaRunsError = "Could not load arena runs: " + err.message;
      } finally {
        this.arenaRunsLoading = false;
      }
    },

    isBlockedArenaModelToken(model) {
      const lower = String(model || "").trim().toLowerCase();
      if (!lower) return true;
      if (["auto", "unknown", "default", "<synthetic>", "none", "null", "n/a", "unconfigured"].includes(lower)) return true;
      if (/^gemini-4-hydrogen(?:-|$)/i.test(lower)) return true;
      if (lower.includes("space-bunny-free")) return true;
      return false;
    },

    isRunnableFireworksModel(model) {
      const raw = String(model || "").trim();
      if (this.isBlockedArenaModelToken(raw)) return false;
      const lower = raw.toLowerCase();
      if (lower.startsWith("accounts/fireworks/models/")) return true;
      if (lower.includes("fireworks")) return true;
      const catalogIds = [
        "qwen4-max",
        "kimi-k3.1-pro",
        "glm-5.3",
        "glm-5.3-flash",
        "qwen3.8-max",
        "deepseek-v4p1-flash-1214",
      ];
      if (catalogIds.includes(lower)) return true;
      if (/^(deepseek|qwen|llama|kimi|moonshot|glm|zhipu|minimax|mistral|mixtral)[-_a-z0-9.]*$/i.test(lower)) return true;
      return false;
    },

    isValidArenaModelSlug(model) {
      const raw = String(model || "").trim();
      if (raw === "auto") return this.arenaFireworksConfigured();
      if (this.harnessOf(raw)) return /^[\w-]+:[\w./:@#[\]-]+$/.test(raw);
      if (!raw || this.isBlockedArenaModelToken(raw)) return false;
      if (this.isRunnableFireworksModel(raw)) return true;
      return /^[A-Za-z0-9._-]+\/[A-Za-z0-9._/-]+$/.test(raw);
    },

    defaultArenaOpenRouterModels() {
      return [
        { id: "anthropic/claude-sonnet-5.5", label: "Claude Sonnet 5.5", provider: "openrouter" },
        { id: "anthropic/claude-opus-5.5", label: "Claude Opus 5.5", provider: "openrouter" },
        { id: "openai/gpt-5.6-luna", label: "GPT-5.6 Luna", provider: "openrouter" },
        { id: "google/gemini-3.8-flash", label: "Gemini 3.8 Flash", provider: "openrouter" },
        { id: "deepseek/deepseek-chat", label: "DeepSeek Chat", provider: "openrouter" },
      ];
    },

    arenaOpenRouterConfigured() {
      if (this.arenaProviders) return Boolean(this.arenaProviders.openrouter_configured);
      return Boolean(this.openrouterSettings?.configured);
    },

    arenaFireworksConfigured() {
      if (this.arenaProviders) return Boolean(this.arenaProviders.fireworks_configured);
      return Boolean(this.semanticStatus?.fireworks_configured);
    },

    arenaAnyProviderConfigured() {
      return this.harnesses.length > 0 || this.arenaOpenRouterConfigured() || this.arenaFireworksConfigured();
    },

    arenaListedModels() {
      return (this.arenaProviders?.curated_models || []).filter((m) => m && m.id);
    },

    // What each model did in the open run. A router also lists the models it
    // chose, most used first.
    arenaModelSummary(detail = this.arenaDetail) {
      const results = detail?.results || [];
      const list = (detail?.run?.models || []).map((model) => {
        const rows = results.filter((r) => r.model === model);
        const times = rows.filter((r) => r.status !== "error").map((r) => Number(r.latency_ms)).sort((a, b) => a - b);
        const short = (name) => String(name || "").split("/").pop();
        const served = new Map();
        for (const name of rows.map((r) => short(r.served_model))) {
          if (name && name !== short(model)) served.set(name, (served.get(name) || 0) + 1);
        }
        return {
          model,
          runs: rows.length,
          passed: rows.filter((r) => r.status === "passed").length,
          errors: rows.filter((r) => r.status === "error").length,
          // No cost at all means that the price is not known.
          cost: rows.some((r) => Number(r.cost_usd) > 0) ? rows.reduce((sum, r) => sum + Number(r.cost_usd || 0), 0) : null,
          seconds: times.length ? (times[Math.floor((times.length - 1) / 2)] + times[Math.floor(times.length / 2)]) / 2000 : null,
          served: Array.from(served).sort((a, b) => b[1] - a[1]).map(([name, count]) => `${name} ×${count}`).join(", "),
        };
      });
      // Bars are relative to the largest value. The best value stands out.
      const rate = (m) => (m.runs ? m.passed / m.runs : null);
      const pick = (values, better) => {
        const known = values.filter((v) => v !== null);
        return known.length > 1 ? better(...known) : null;
      };
      const bestRate = pick(list.map(rate), Math.max);
      const bestCost = pick(list.map((m) => m.cost), Math.min);
      const bestTime = pick(list.map((m) => m.seconds), Math.min);
      const maxCost = Math.max(0, ...list.map((m) => m.cost || 0));
      const maxTime = Math.max(0, ...list.map((m) => m.seconds || 0));
      return list.map((m) => ({
        ...m,
        best: {
          passed: bestRate > 0 && rate(m) === bestRate,
          cost: bestCost !== null && m.cost === bestCost,
          seconds: bestTime !== null && m.seconds === bestTime,
        },
        share: {
          passed: 100 * (rate(m) || 0),
          cost: maxCost ? (100 * (m.cost || 0)) / maxCost : 0,
          seconds: maxTime ? (100 * (m.seconds || 0)) / maxTime : 0,
        },
      }));
    },

    arenaCuratedOpenRouterModels() {
      if (!this.arenaOpenRouterConfigured()) return [];
      const curated = this.arenaListedModels().filter((m) => m.provider === "openrouter");
      return curated.length ? curated : this.defaultArenaOpenRouterModels();
    },

    async loadArenaProviders() {
      if (this.arenaProvidersLoading) return;
      this.arenaProvidersLoading = true;
      this.arenaProvidersError = "";
      try {
        const data = await fetchJson("/api/arena/providers");
        this.arenaProviders = {
          openrouter_configured: Boolean(data?.openrouter_configured),
          fireworks_configured: Boolean(data?.fireworks_configured),
          curated_models: Array.isArray(data?.curated_models) ? data.curated_models : [],
        };
      } catch (err) {
        const openrouterConfigured = Boolean(this.openrouterSettings?.configured);
        this.arenaProviders = {
          openrouter_configured: openrouterConfigured,
          fireworks_configured: Boolean(this.semanticStatus?.fireworks_configured),
          curated_models: openrouterConfigured ? this.defaultArenaOpenRouterModels() : [],
        };
        this.arenaProvidersError = err && err.message ? String(err.message) : "Provider discovery unavailable";
      } finally {
        this.arenaProvidersLoading = false;
      }
    },

    arenaModelProvider(model) {
      const raw = String(model || "").trim();
      if (this.harnessOf(raw)) return "harness";
      const lower = raw.toLowerCase();
      const curated = this.arenaCuratedOpenRouterModels().find(
        (m) => String(m.id || "").toLowerCase() === lower
      );
      if (curated && curated.provider) return String(curated.provider).toLowerCase();
      if (lower.startsWith("accounts/fireworks/") || lower.includes("fireworks")) return "fireworks";
      if (lower.includes("/")) return "openrouter";
      return "fireworks";
    },

    arenaModelProviderLabel(model) {
      return this.harnessOf(model)?.name || (this.arenaModelProvider(model) === "openrouter" ? "OpenRouter" : "Fireworks");
    },

    arenaOpenRouterModels() {
      return this.arenaModelsPool.filter((m) => this.arenaModelProvider(m) === "openrouter");
    },

    arenaFireworksModels() {
      return this.arenaModelsPool.filter((m) => this.arenaModelProvider(m) === "fireworks");
    },

    arenaModelLabel(model) {
      const lower = String(model || "").trim().toLowerCase();
      const match = this.arenaListedModels().find((m) => String(m.id).toLowerCase() === lower);
      return match && match.label ? String(match.label) : "";
    },

    async loadArenaModelsPool() {
      if (!this.arenaProviders && !this.arenaProvidersLoading) {
        await this.loadArenaProviders();
      }
      const pool = new Set(this.harnesses.flatMap((h) => h.models.map((m) => m.id)));
      const fireworks = this.arenaListedModels().filter((m) => m.provider === "fireworks");
      for (const m of [...fireworks, ...this.arenaCuratedOpenRouterModels()]) {
        const raw = String(m?.id || "").trim();
        if (raw && this.isValidArenaModelSlug(raw)) pool.add(raw);
      }
      for (const model of this.arenaAddedModels || []) {
        const raw = String(model || "").trim();
        if (raw && this.isValidArenaModelSlug(raw)) pool.add(raw);
      }
      const configuredModel = String(this.semanticStatus?.model || "").trim();
      if (
        this.arenaFireworksConfigured() &&
        configuredModel &&
        configuredModel !== "unconfigured" &&
        this.isRunnableFireworksModel(configuredModel)
      ) {
        pool.add(configuredModel);
      }
      this.arenaModelsPool = Array.from(pool);
      const selected = {};
      for (const model of this.arenaModelsPool) {
        selected[model] = Boolean(this.arenaSelectedModels?.[model]);
      }
      // A useful first comparison: the router, a cheap model and a strong one.
      if (!Object.values(selected).some(Boolean)) {
        for (const model of ["auto", "accounts/fireworks/models/glm-5p3-flash", "accounts/fireworks/models/glm-5p3"]) {
          if (model in selected) selected[model] = true;
        }
        if (!Object.values(selected).some(Boolean)) {
          for (const model of this.arenaModelsPool.slice(0, 2)) selected[model] = true;
        }
      }
      this.arenaSelectedModels = selected;
    },

    addArenaCustomModel() {
      const raw = this.arenaCustomModel.trim();
      if (!raw) return;
      const matches = this.filteredModelPool();
      const ids = matches.length === 1 ? matches : raw.split(",").map((s) => s.trim()).filter((m) => this.isValidArenaModelSlug(m));
      if (!ids.length || (matches.length > 1 && !raw.includes("/"))) {
        this.arenaStartError = matches.length > 1 ? "" : "No model has this name. Paste its full id, such as accounts/fireworks/models/… or provider/model.";
        return;
      }
      this.arenaStartError = "";
      this.arenaAddedModels = Array.from(new Set([...(this.arenaAddedModels || []), ...ids]));
      this.modelsTouched = true;
      for (const id of ids) this.arenaSelectedModels[id] = true;
      this.arenaCustomModel = "";
      this.loadArenaModelsPool();
    },

    toggleArenaModel(model) {
      this.modelsTouched = true;
      this.arenaSelectedModels = { ...this.arenaSelectedModels, [model]: !this.arenaSelectedModels[model] };
    },

    selectedArenaModels() {
      return this.arenaModelsPool.filter((m) => this.arenaSelectedModels[m]);
    },

    async startArenaRun() {
      if (this.arenaStartBusy) return;
      const models = this.selectedArenaModels();
      if (!this.benchSelectedId) {
        this.arenaStartError = "Select a benchmark first.";
        return;
      }
      if (!models.length) {
        this.arenaStartError = "Select at least one model.";
        return;
      }
      this.arenaStartBusy = true;
      this.arenaStartError = "";
      try {
        const body = {
          benchmark_id: Number(this.benchSelectedId),
          models,
          attempts_per_task: Number(this.arenaAttempts) || 1,
          concurrency: Number(this.arenaConcurrency) || 2,
          max_output_tokens: Number(this.arenaMaxTokens) || 2048,
          spend_limit_usd: Number(this.arenaSpendCap) > 0 ? Number(this.arenaSpendCap) : null,
          allow_local_exec: !!this.benchAllowLocalExec,
          execution_mode: this.arenaExecutionMode || "patch",
          max_turns: Number(this.arenaMaxTurns) || 8,
          allow_draft_experimental: !!this.arenaAllowDraftExperimental,
        };
        const data = await fetchJson("/api/arena/runs", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(body),
        });
        this.arenaActiveRunId = data.run_id;
        await this.loadArenaRuns();
        await this.loadArenaRun(data.run_id, true);
      } catch (err) {
        this.arenaStartError = err.message;
      } finally {
        this.arenaStartBusy = false;
      }
    },

    async loadArenaRun(runId, startPolling = false) {
      if (!runId) return;
      this.arenaActiveRunId = runId;
      this.arenaDetailLoading = true;
      this.arenaDetailError = "";
      try {
        const detail = await fetchJson("/api/arena/runs/" + encodeURIComponent(runId));
        this.arenaDetail = detail;
        if (detail.run?.benchmark_id && detail.run.benchmark_id !== this.arenaRunBenchmark?.benchmark?.id) {
          try {
            this.arenaRunBenchmark = await fetchJson("/api/benchmarks/" + encodeURIComponent(detail.run.benchmark_id));
          } catch {
            this.arenaRunBenchmark = null;
          }
        }
        if (startPolling && ["queued", "running"].includes(detail.run?.status)) {
          this.pollArenaRun();
        } else if (!["queued", "running"].includes(detail.run?.status)) {
          if (arenaPollTimer) clearInterval(arenaPollTimer);
          arenaPollTimer = null;
        }
      } catch (err) {
        this.arenaDetail = null;
        this.arenaDetailError = "Could not load run: " + err.message;
      } finally {
        this.arenaDetailLoading = false;
      }
    },

    pollArenaRun() {
      if (arenaPollTimer) clearInterval(arenaPollTimer);
      arenaPollTimer = setInterval(async () => {
        const runId = this.arenaActiveRunId;
        if (!runId) {
          if (arenaPollTimer) clearInterval(arenaPollTimer);
          arenaPollTimer = null;
          return;
        }
        try {
          const detail = await fetchJson("/api/arena/runs/" + encodeURIComponent(runId));
          this.arenaDetail = detail;
          if (!["queued", "running"].includes(detail.run?.status)) {
            if (arenaPollTimer) clearInterval(arenaPollTimer);
            arenaPollTimer = null;
            await this.loadArenaRuns();
            if (this.benchTab === "results") this.arenaActiveRunId = runId;
            if (this.view === "experiments" && this.experimentsTab === "runs") this.showRunResult();
          }
        } catch {
          if (arenaPollTimer) clearInterval(arenaPollTimer);
          arenaPollTimer = null;
        }
      }, 1000);
    },

    async cancelArenaRun() {
      const runId = this.arenaActiveRunId;
      if (!runId || this.arenaCancelBusy) return;
      this.arenaCancelBusy = true;
      try {
        await fetchJson("/api/arena/runs/" + encodeURIComponent(runId) + "/cancel", { method: "POST" });
        await this.loadArenaRun(runId, false);
        await this.loadArenaRuns();
      } catch (err) {
        this.arenaDetailError = "Cancel failed: " + err.message;
      } finally {
        this.arenaCancelBusy = false;
      }
    },

    arenaFinishedRuns() {
      return (this.arenaRuns || []).filter((r) =>
        ["completed", "budget_exhausted", "provider_failure", "partially_completed", "cancelled", "failed"].includes(r.status)
      );
    },

    arenaRunStatusLabel(status) {
      const labels = {
        completed: "completed",
        budget_exhausted: "budget exhausted",
        provider_failure: "provider failure",
        partially_completed: "done, some answers missing",
        cancelled: "cancelled",
        failed: "failed",
        running: "running",
        queued: "queued",
      };
      return labels[status] || status || "—";
    },

    async loadAbArtifacts() {
      try {
        const list = await fetchJson("/api/optimizer/artifacts?limit=50");
        this.abArtifacts = Array.isArray(list) ? list : [];
        if (!this.abArtifactId && this.abArtifacts.length > 0) {
          this.abArtifactId = this.abArtifacts[0].id;
        }
      } catch {
        this.abArtifacts = [];
      }
    },

    async loadAbRuns() {
      try {
        const list = await fetchJson("/api/arena/ab-runs");
        this.abRuns = Array.isArray(list) ? list : [];
        if (!this.abActiveRunId && this.abRuns.length > 0) {
          await this.loadAbRun(this.abRuns[0].id, false);
        }
      } catch {
        this.abRuns = [];
      }
    },

    async startContextAbRun() {
      if (this.abStartBusy) return;
      const models = this.selectedArenaModels();
      if (!this.benchSelectedId) {
        this.abStartError = "Select a benchmark first.";
        return;
      }
      if (!models.length) {
        this.abStartError = "Select at least one model.";
        return;
      }
      if (!this.abArtifactId) {
        this.abStartError = "Select an Optimizer artifact.";
        return;
      }
      this.abStartBusy = true;
      this.abStartError = "";
      try {
        const body = {
          benchmark_id: Number(this.benchSelectedId),
          models,
          artifact_id: Number(this.abArtifactId),
          attempts_per_task: Number(this.arenaAttempts) || 1,
          concurrency: Number(this.arenaConcurrency) || 2,
          max_output_tokens: Number(this.arenaMaxTokens) || 2048,
          spend_limit_usd: Number(this.arenaSpendCap) > 0 ? Number(this.arenaSpendCap) : null,
          allow_local_exec: !!this.benchAllowLocalExec,
        };
        const data = await fetchJson("/api/arena/ab-runs", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(body),
        });
        this.abActiveRunId = data.id;
        await this.loadAbRuns();
        await this.loadAbRun(data.id, true);
      } catch (err) {
        this.abStartError = err.message;
      } finally {
        this.abStartBusy = false;
      }
    },

    async loadAbRun(id, startPolling = false) {
      if (!id) return;
      this.abActiveRunId = Number(id);
      try {
        const detail = await fetchJson("/api/arena/ab-runs/" + encodeURIComponent(id));
        this.abDetail = detail;
        if (startPolling && ["queued", "running"].includes(detail.status)) {
          this.pollAbRun();
        } else if (!["queued", "running"].includes(detail.status) && abPollTimer) {
          clearInterval(abPollTimer);
          abPollTimer = null;
        }
      } catch {
        this.abDetail = null;
      }
    },

    pollAbRun() {
      if (abPollTimer) clearInterval(abPollTimer);
      abPollTimer = setInterval(async () => {
        const id = this.abActiveRunId;
        if (!id) {
          clearInterval(abPollTimer);
          abPollTimer = null;
          return;
        }
        try {
          const detail = await fetchJson("/api/arena/ab-runs/" + encodeURIComponent(id));
          this.abDetail = detail;
          if (!["queued", "running"].includes(detail.status)) {
            clearInterval(abPollTimer);
            abPollTimer = null;
            await this.loadAbRuns();
          }
        } catch {
          clearInterval(abPollTimer);
          abPollTimer = null;
        }
      }, 1000);
    },

    abDeltaClass(delta) {
      const val = Number(delta || 0);
      if (val > 0.0001) return "ab-delta-pos";
      if (val < -0.0001) return "ab-delta-neg";
      return "";
    },

    formatDeltaPct(delta) {
      const pts = Math.round(Number(delta || 0) * 100);
      if (pts > 0) return "+" + pts + " pp";
      if (pts < 0) return pts + " pp";
      return "0 pp";
    },

    formatDeltaMs(delta) {
      if (delta === null || delta === undefined) return "—";
      const ms = Math.round(Number(delta));
      if (ms > 0) return "+" + ms + " ms";
      return ms + " ms";
    },

    formatDeltaUsd(delta) {
      const val = Number(delta || 0);
      const sign = val > 0 ? "+" : val < 0 ? "-" : "";
      return sign + this.fmtUsd(Math.abs(val));
    },

    fmtCostPerPass(value) {
      if (value === null || value === undefined || Number.isNaN(Number(value))) return "—";
      const n = Number(value);
      if (Math.abs(n) < 0.10) return "$" + n.toFixed(4);
      return formatUsd(n);
    },

    arenaMatrixCell(taskId, model) {
      return (this.shownRun()?.matrix || []).find((c) => c.task_id === taskId && c.model === model) || null;
    },

    arenaCellState(cell) {
      if (!cell) return "pending";
      if (Number(cell.running) > 0) return "running";
      if (Number(cell.passed) > 0) return Number(cell.passed) < Number(cell.attempts) ? "mixed" : "passed";
      if (Number(cell.attempts) === 0) return "pending";
      return "failed";
    },

    arenaCellSymbol(cell) {
      const state = this.arenaCellState(cell);
      if (Number(cell?.attempts) > 1 && state !== "running") return cell.passed + "/" + cell.attempts;
      if (state === "passed") return "✓";
      if (state === "failed") return "✗";
      return "…";
    },

    arenaCellTitle(task, model) {
      const cell = this.arenaMatrixCell(task.id, model);
      if (!cell) return model + ": not started";
      const parts = [model + ": " + this.arenaCellState(cell)];
      parts.push(pluralize(cell.attempts, "attempt") + ", " + cell.passed + " passed");
      if (cell.median_latency_ms !== null && cell.median_latency_ms !== undefined) parts.push("median " + Math.round(cell.median_latency_ms) + " ms");
      if (Number(cell.cost_usd) > 0) parts.push(this.fmtUsd(cell.cost_usd));
      return parts.join(" · ");
    },

    inspectArenaCell(task, model) {
      const results = (this.arenaDetail?.results || [])
        .filter((r) => r.task_id === task.id && r.model === model)
        .sort((a, b) => b.attempt - a.attempt);
      this.arenaInspect = { taskId: task.id, model, results };
    },

    arenaInspectTask() {
      const taskId = this.arenaInspect?.taskId;
      return (this.arenaDetail?.tasks || []).find((t) => t.id === taskId) || null;
    },

    arenaInspectPrompt() {
      const task = this.arenaInspectTask();
      if (!task) return "";
      const benchTask = (this.arenaRunBenchmark?.tasks || []).find((t) => t.id === task.id);
      if (!benchTask) return "";
      const parts = [benchTask.prompt];
      if (benchTask.starter_code && benchTask.starter_code.trim()) {
        parts.push("Starter code:\n```\n" + benchTask.starter_code + "\n```");
      }
      const constraints = this.taskConstraints(benchTask);
      if (constraints.length) parts.push("Constraints:\n" + constraints.map((c) => "- " + c).join("\n"));
      return parts.join("\n\n");
    },

    arenaInspectVerifierOutput(row) {
      return this.safeJsonParse(row?.verifier_output_json);
    },

    arenaInspectVerifierDetails(row) {
      const output = this.arenaInspectVerifierOutput(row);
      return output?.details || null;
    },

    arenaInspectIsPatch(row) {
      const details = this.arenaInspectVerifierDetails(row);
      return !!(
        details &&
        details.patch_applied !== undefined &&
        !Array.isArray(details.tool_trace)
      );
    },

    arenaInspectIsAgentic(row) {
      const details = this.arenaInspectVerifierDetails(row);
      return !!(details && Array.isArray(details.tool_trace));
    },

    // ---- Leaderboard ----

    async loadLeaderboard() {
      this.leaderboardLoading = true;
      this.leaderboardError = "";
      const params = new URLSearchParams();
      if (this.leaderboardBenchmarkId) params.set("benchmark_id", String(this.leaderboardBenchmarkId));
      if (this.leaderboardObjective) params.set("objective", this.leaderboardObjective);
      params.set("mode", this.leaderboardMode === "exploratory" ? "exploratory" : "matched");
      try {
        this.leaderboard = await fetchJson("/api/leaderboard?" + params.toString());
      } catch (err) {
        this.leaderboard = null;
        this.leaderboardError = "Could not load leaderboard: " + err.message;
      } finally {
        this.leaderboardLoading = false;
      }
    },

    setLeaderboardBenchmark() {
      this.navigate(this.leaderboardHash());
    },

    setLeaderboardObjective(objective) {
      this.leaderboardObjective = objective;
      this.navigate(this.leaderboardHash());
    },

    setLeaderboardMode(mode) {
      if (mode !== "matched" && mode !== "exploratory") return;
      this.leaderboardMode = mode;
      this.navigate(this.leaderboardHash());
    },

    leaderboardHash() {
      const params = new URLSearchParams();
      params.set("tab", "leaderboard");
      params.set("benchmark", String(this.leaderboardBenchmarkId || "all"));
      if (this.leaderboardObjective && this.leaderboardObjective !== "best_quality") params.set("objective", this.leaderboardObjective);
      if (this.leaderboardMode === "exploratory") params.set("mode", "exploratory");
      const q = params.toString();
      return "#/experiments" + (q ? "?" + q : "");
    },

    leaderboardModels() {
      const models = (this.leaderboard?.models || []).slice();
      models.sort((a, b) => {
        const wa = a.weighted_pass_rate === null || a.weighted_pass_rate === undefined ? -1 : a.weighted_pass_rate;
        const wb = b.weighted_pass_rate === null || b.weighted_pass_rate === undefined ? -1 : b.weighted_pass_rate;
        if (wb !== wa) return wb - wa;
        return b.pass_rate - a.pass_rate;
      });
      return models;
    },

    leaderboardDailyDriver() {
      const lb = this.leaderboard;
      if (!lb || !(lb.models || []).length) return null;
      return lb.selected_recommendation || lb.recommendations?.[this.leaderboardObjective] || null;
    },

    leaderboardWeightLabel() {
      const weights = this.leaderboard?.workload_weights || [];
      if (!weights.length) return "No workload categories observed yet.";
      return weights.map((w) => w.category + " " + Math.round(w.weight * 100) + "%").join(" · ");
    },

    // ---- Workload Fingerprint & Active-Time Accounting ----

    async loadWorkloadView() {
      await Promise.all([this.loadWorkloadFingerprint(), this.loadActivityMetrics()]);
    },

    workloadDateRangeParams() {
      const resolved = this.dateRangeResolved();
      const params = new URLSearchParams();
      params.set("range", resolved.kind);
      if (resolved.from) params.set("from", resolved.from);
      if (resolved.to) params.set("to", resolved.to);
      return params;
    },

    async loadWorkloadFingerprint() {
      this.workloadLoading = true;
      this.workloadError = "";
      try {
        const params = this.workloadDateRangeParams();
        this.workload = await this.cachedApiJson("/api/workload/fingerprint", params, () => this.loadWorkloadFingerprint());
      } catch (err) {
        this.workload = null;
        this.workloadError = "Could not load workload fingerprint: " + err.message;
      } finally {
        this.workloadLoading = false;
      }
    },

    async loadActivityMetrics() {
      this.activityLoading = true;
      this.activityError = "";
      try {
        const params = this.workloadDateRangeParams();
        this.activityMetrics = await this.cachedApiJson("/api/analytics/activity", params, () => this.loadActivityMetrics());
      } catch (err) {
        this.activityMetrics = null;
        this.activityError = "Could not load activity metrics: " + err.message;
      } finally {
        this.activityLoading = false;
      }
    },

    async refineWorkload() {
      if (this.workloadRefining) return;
      if (!this.semanticStatus) await this.loadSemanticStatus();
      if (!this.fireworksModelReady()) {
        this.workloadRefineError = "This needs a Fireworks key. Add one in Settings.";
        return;
      }
      this.workloadRefining = true;
      this.workloadRefineError = "";
      this.workloadRefineNotice = "";
      try {
        const resolved = this.dateRangeResolved();
        const data = await fetchJson("/api/workload/refine", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            from: resolved.from || null,
            to: resolved.to || null,
          }),
        });
        this.workload = data;
        this.workloadRefineNotice = "Semantic refinement complete: method is now " + (data.method || "semantic_refined") + ".";
      } catch (err) {
        this.workloadRefineError = "Refinement failed: " + err.message;
      } finally {
        this.workloadRefining = false;
      }
    },

    setPersonalSuiteType(suiteType) {
      if (!this.workloadSuiteTypeOptions.some((s) => s.key === suiteType)) return;
      this.personalSuiteType = suiteType;
    },

    setPersonalTaskCount(count) {
      const value = parseInt(count, 10);
      this.personalTaskCount = this.workloadTaskCountOptions.includes(value) ? value : 8;
    },

    async generatePersonalSuite() {
      if (this.personalBusy) return;
      this.personalBusy = true;
      this.personalError = "";
      this.personalNotice = "";
      const suiteType = this.personalSuiteType || "daily_driver";
      const selectedSuite = (this.workload?.suites || []).find((s) => s.suite_type === suiteType);
      const weights = selectedSuite?.capability_weights || null;
      const resolved = this.dateRangeResolved();
      const fingerprintMethod =
        this.workload?.method === "semantic_refined" || this.workload?.refinement_applied
          ? "semantic_refined"
          : "deterministic";
      const parsedTaskCount = parseInt(this.personalTaskCount, 10);
      const taskCount = this.workloadTaskCountOptions.includes(parsedTaskCount) ? parsedTaskCount : 8;
      this.personalTaskCount = taskCount;
      const body = {
        suite_type: suiteType,
        task_count: taskCount,
        seed: String(this.personalSeed || "").trim() ? Number(String(this.personalSeed).trim()) : null,
        use_fireworks_params: !!this.personalUseFireworksParams,
        capability_weights: weights && Object.keys(weights).length ? weights : null,
        fingerprint_method: fingerprintMethod,
        period_from: this.workload?.from || resolved.from || null,
        period_to: this.workload?.to || resolved.to || null,
      };
      if (body.seed === null || Number.isNaN(body.seed)) body.seed = null;
      try {
        const detail = await fetchJson("/api/benchmarks/generate-personalized", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(body),
        });
        this.personalNotice = "Generated verified suite with " + pluralize((detail.tasks || []).length, "task") + ".";
        const benchmarkId = detail.benchmark?.id;
        if (benchmarkId) this.leaderboardBenchmarkId = String(benchmarkId);
        await this.loadBenchmarks();
        if (benchmarkId) {
          this.view = "experiments";
          this.experimentsTab = "benchmarks";
          this.benchTab = "library";
          this.benchSelectedId = Number(benchmarkId) || benchmarkId;
          this.sidebarMobileOpen = false;
          this.navigate(this.benchHash({ tab: "library", benchmark: benchmarkId }));
          await this.loadBenchmarkDetail(benchmarkId);
        }
      } catch (err) {
        this.personalError = "Generation failed: " + err.message;
      } finally {
        this.personalBusy = false;
      }
    },

    workloadMethodLabel(method) {
      return method === "semantic_refined" ? "semantic refined" : "deterministic";
    },

    fmtDurationSecs(secs) {
      if (secs === null || secs === undefined || Number.isNaN(Number(secs))) return "—";
      const total = Math.max(0, Math.round(Number(secs)));
      const hours = Math.floor(total / 3600);
      const minutes = Math.floor((total % 3600) / 60);
      const seconds = total % 60;
      if (hours >= 10) return this.fmtNum(Math.round(total / 3600)) + " h";
      if (hours > 0) return hours + " h " + minutes + " min";
      if (minutes > 0) return minutes + " min" + (seconds ? " " + seconds + " s" : "");
      return seconds + " s";
    },

    recommendedTaskCountFor(suiteType) {
      const suite = (this.workload?.suites || []).find((s) => s.suite_type === suiteType);
      return suite ? this.fmtNum(suite.recommended_task_count) : "—";
    },

    taskParametricInfo(task) {
      if (!task || !task.validation_report_json) return null;
      try {
        const report = JSON.parse(task.validation_report_json);
        if (report && typeof report === "object" && report.template_id && Number.isFinite(Number(report.mutants_rejected))) {
          return {
            templateId: String(report.template_id),
            mutantsRejected: Number(report.mutants_rejected),
            mutantsChecked: Number.isFinite(Number(report.mutants_checked)) ? Number(report.mutants_checked) : null,
            isPythonExec: false,
          };
        }
        // python_exec tasks persist mutant-check metadata inside the
        // `mutants_fail` validation check (details: "name=failed, ...").
        const checks = Array.isArray(report?.checks) ? report.checks : [];
        const mutantCheck = checks.find(
          (c) => c && typeof c === "object" && c.name === "mutants_fail" && typeof c.details === "string" && c.details.includes("=")
        );
        if (mutantCheck) {
          const entries = mutantCheck.details.split(",").map((s) => s.trim()).filter(Boolean);
          if (entries.length && entries.every((e) => e.includes("="))) {
            const killed = entries.filter((e) => e.endsWith("=failed")).length;
            return {
              templateId: "python_exec",
              mutantsRejected: killed,
              mutantsChecked: entries.length,
              isPythonExec: true,
            };
          }
        }
      } catch {}
      return null;
    },

    taskParametricTitle(task) {
      const info = this.taskParametricInfo(task);
      if (!info) return "";
      const checkedPart = info.mutantsChecked !== null && info.mutantsChecked !== undefined ? pluralize(info.mutantsChecked, "mutant") + " checked, " : "";
      return checkedPart + pluralize(info.mutantsRejected, "mutant") + " rejected";
    },

    taskParametricLabel(task) {
      const info = this.taskParametricInfo(task);
      if (!info) return "";
      if (info.isPythonExec) {
        const total = info.mutantsChecked !== null && info.mutantsChecked !== undefined ? "/" + info.mutantsChecked : "";
        return "python_exec · " + info.mutantsRejected + total + " mutants killed";
      }
      return "Parametric · " + info.mutantsRejected + " mutants rejected";
    },

    // ---- Environment Lab ----

    async loadEnvironments() {
      this.environmentsLoading = true;
      this.environmentsError = "";
      try {
        const params = new URLSearchParams();
        if (this.environmentsStatusFilter) params.set("status", this.environmentsStatusFilter);
        this.environmentsInventory = await fetchJson("/api/environments?" + params.toString());
      } catch (err) {
        this.environmentsInventory = null;
        this.environmentsError = "Could not load environments: " + err.message;
      } finally {
        this.environmentsLoading = false;
      }
    },

    async loadEnvironmentBackends() {
      this.envBackendsLoading = true;
      this.envBackendsError = "";
      try {
        this.envBackends = await fetchJson("/api/environments/backends");
      } catch (err) {
        this.envBackends = null;
        this.envBackendsError = "Could not load execution backends: " + err.message;
      } finally {
        this.envBackendsLoading = false;
      }
    },

    envExecutionModeLabel(mode) {
      const value = String(mode || "").trim();
      if (value === "remote_sandbox_api") return "Experimental remote sandbox API";
      if (value === "docker_isolated") return "Docker isolated";
      if (value === "built_in_verifiers_only") return "Built-in verifier mode";
      if (value === "local_worktree_isolated") return "Local worktree isolated";
      if (value === "disabled") return "Disabled";
      return value || "unknown";
    },

    filteredEnvironments() {
      const rows = this.environmentsInventory?.environments || [];
      if (!this.environmentsProjectFilter) return rows;
      return rows.filter((e) => Number(e.project_id) === Number(this.environmentsProjectFilter));
    },

    setEnvironmentStatusFilter() {
      const params = new URLSearchParams();
      if (this.environmentsStatusFilter) params.set("status", this.environmentsStatusFilter);
      if (this.environmentsProjectFilter) params.set("project_id", String(this.environmentsProjectFilter));
      const q = params.toString();
      this.navigate("#/environments" + (q ? "?" + q : ""));
    },

    clearEnvironmentProjectFilter() {
      this.environmentsProjectFilter = null;
      this.setEnvironmentStatusFilter();
    },

    async discoverEnvironments() {
      if (this.environmentsDiscoverBusy) return;
      this.environmentsDiscoverBusy = true;
      this.environmentsDiscoverError = "";
      this.environmentsDiscoverNotice = "";
      try {
        const data = await fetchJson("/api/environments/discover", { method: "POST" });
        clearUiApiCache();
        this.environmentsDiscoverNotice = "Discovery complete: " + pluralize((data.candidates || []).length, "candidate") + " found, " + data.upserted + " upserted.";
        await this.loadEnvironments();
      } catch (err) {
        this.environmentsDiscoverError = "Discovery failed: " + err.message;
      } finally {
        this.environmentsDiscoverBusy = false;
      }
    },

    async openEnvironmentDetail(id) {
      if (!id) return;
      this.envSelectedId = id;
      this.envDetailLoading = true;
      this.envDetailError = "";
      this.envPreflightResult = null;
      this.envExportJson = "";
      this.envNotice = "";
      this.envMineResult = null;
      this.envVerifyResult = null;
      this.envCompileResult = null;
      this.envMineError = "";
      this.envVerifyError = "";
      this.envCompileError = "";
      this.envVerifyConfirm = false;
      this.envCompileContextMode = "blind_repo_tree";
      try {
        const detail = await fetchJson("/api/environments/" + encodeURIComponent(id));
        this.envDetail = detail;
        this.envEditBaseCommit = detail.base_commit || "";
        this.envEditVerifyCmd = detail.verify_cmd || "";
        await this.loadEnvironmentVerifications(id);
      } catch (err) {
        this.envDetail = null;
        this.envDetailError = "Could not load environment: " + err.message;
      } finally {
        this.envDetailLoading = false;
      }
    },

    async loadEnvironmentVerifications(id) {
      const envId = id || this.envSelectedId;
      if (!envId) {
        this.envVerifications = [];
        return;
      }
      this.envVerificationsLoading = true;
      try {
        const rows = await fetchJson("/api/environments/" + encodeURIComponent(envId) + "/verifications");
        this.envVerifications = Array.isArray(rows) ? rows : [];
      } catch {
        this.envVerifications = [];
      } finally {
        this.envVerificationsLoading = false;
      }
    },

    envLatestProof() {
      return this.envVerifyResult || (this.envVerifications || [])[0] || null;
    },

    async mineEnvironmentGit() {
      if (!this.envSelectedId || this.envMineBusy) return;
      this.envMineBusy = true;
      this.envMineError = "";
      this.envNotice = "";
      this.envNoticeError = false;
      try {
        const body = {};
        if (this.envEditBaseCommit.trim()) body.base_commit = this.envEditBaseCommit.trim();
        const data = await fetchJson("/api/environments/" + encodeURIComponent(this.envSelectedId) + "/mine-git", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(body),
        });
        this.envMineResult = data;
        this.envDetail = {
          ...this.envDetail,
          base_commit: data.base_commit,
          end_commit: data.end_commit,
          test_patch: data.test_patch,
          code_patch: data.code_patch,
        };
        this.envEditBaseCommit = data.base_commit || this.envEditBaseCommit;
        this.envNotice = "Mined episode: base " + String(data.base_commit || "").slice(0, 10) + " to end " + String(data.end_commit || "").slice(0, 10) + ". Test patch and code patch separated.";
        await this.loadEnvironments();
      } catch (err) {
        this.envMineError = "Mine failed: " + err.message;
      } finally {
        this.envMineBusy = false;
      }
    },

    async runEnvironmentVerifyGate() {
      if (!this.envSelectedId || this.envVerifyBusy) return;
      if (!this.envVerifyConfirm) {
        this.envVerifyError = "Confirm isolated temporary worktree execution first.";
        return;
      }
      this.envVerifyBusy = true;
      this.envVerifyError = "";
      this.envNotice = "";
      this.envNoticeError = false;
      try {
        const data = await fetchJson("/api/environments/" + encodeURIComponent(this.envSelectedId) + "/verify-gate", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ confirm_execution: true, timeout_secs: 60, prefer_docker: false }),
        });
        this.envVerifyResult = data;
        this.envNotice = data.verified_fail_to_pass
          ? "Fail-to-pass verification passed. Environment promoted to verified."
          : "Verification did not prove fail-before / pass-after. Environment was not promoted.";
        await this.openEnvironmentDetail(this.envSelectedId);
        this.envVerifyResult = data;
        await this.loadEnvironments();
      } catch (err) {
        this.envVerifyError = "Verify gate failed: " + err.message;
      } finally {
        this.envVerifyBusy = false;
      }
    },

    async compileEnvironmentBenchmark() {
      if (!this.envSelectedId || this.envCompileBusy) return;
      this.envCompileBusy = true;
      this.envCompileError = "";
      this.envNotice = "";
      this.envNoticeError = false;
      try {
        const detail = await fetchJson("/api/environments/" + encodeURIComponent(this.envSelectedId) + "/compile-benchmark", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            dry_run: false,
            context_mode: this.envCompileContextMode || "blind_repo_tree",
          }),
        });
        this.envCompileResult = {
          benchmark_id: detail.benchmark?.id,
          name: detail.benchmark?.name,
          task_count: (detail.tasks || []).length,
          validation_status: detail.tasks?.[0]?.validation_status || "draft",
          context_mode: this.envCompileContextMode || "blind_repo_tree",
        };
        this.envNotice = "Compiled executable benchmark #" + this.envCompileResult.benchmark_id + " (" + this.envCompileResult.validation_status + ").";
        await this.loadBenchmarks();
      } catch (err) {
        this.envCompileError = "Compile failed: " + err.message;
      } finally {
        this.envCompileBusy = false;
      }
    },

    closeEnvironmentDrawer() {
      this.envSelectedId = null;
      this.envDetail = null;
      this.envPreflightResult = null;
      this.envExportJson = "";
      this.envNotice = "";
      this.envMineResult = null;
      this.envVerifyResult = null;
      this.envCompileResult = null;
      this.envVerifications = [];
      this.envMineError = "";
      this.envVerifyError = "";
      this.envCompileError = "";
      this.envVerifyConfirm = false;
      const params = new URLSearchParams();
      if (this.environmentsStatusFilter) params.set("status", this.environmentsStatusFilter);
      if (this.environmentsProjectFilter) params.set("project_id", String(this.environmentsProjectFilter));
      const q = params.toString();
      if (history.replaceState) history.replaceState(null, "", "#/environments" + (q ? "?" + q : ""));
    },

    applyEnvironmentCommit(commit) {
      if (!commit) return;
      this.envEditBaseCommit = commit.sha;
    },

    async saveEnvironmentEdits() {
      if (!this.envSelectedId || this.envSaveBusy) return;
      this.envSaveBusy = true;
      this.envNotice = "";
      this.envNoticeError = false;
      try {
        const body = {
          base_commit: this.envEditBaseCommit.trim() || null,
          verify_cmd: this.envEditVerifyCmd.trim() || null,
        };
        const record = await fetchJson("/api/environments/" + encodeURIComponent(this.envSelectedId), {
          method: "PATCH",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(body),
        });
        this.envDetail = { ...this.envDetail, ...record };
        this.envNotice = "Saved base commit and verify command. Checklist and readiness were recomputed.";
        await this.loadEnvironments();
      } catch (err) {
        this.envNotice = "Save failed: " + err.message;
        this.envNoticeError = true;
      } finally {
        this.envSaveBusy = false;
      }
    },

    async runEnvironmentPreflight() {
      if (!this.envSelectedId || this.envPreflightBusy) return;
      this.envPreflightBusy = true;
      this.envPreflightResult = null;
      try {
        this.envPreflightResult = await fetchJson("/api/environments/" + encodeURIComponent(this.envSelectedId) + "/preflight", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            base_commit: this.envEditBaseCommit.trim() || null,
            verify_cmd: this.envEditVerifyCmd.trim() || null,
          }),
        });
      } catch (err) {
        this.envPreflightResult = { error: err.message };
      } finally {
        this.envPreflightBusy = false;
      }
    },

    async exportEnvironment() {
      if (!this.envSelectedId || this.envExportBusy) return;
      this.envExportBusy = true;
      try {
        const manifest = await fetchJson("/api/environments/" + encodeURIComponent(this.envSelectedId) + "/export");
        this.envExportJson = JSON.stringify(manifest, null, 2);
      } catch (err) {
        this.envExportJson = "Export failed: " + err.message;
      } finally {
        this.envExportBusy = false;
      }
    },

    async sendEnvironmentToBenchmarks() {
      if (!this.envSelectedId || this.envSendBusy) return;
      this.envSendBusy = true;
      try {
        const envId = this.envSelectedId;
        this.closeMobileSidebar();
        this.closeEnvironmentDrawer();
        this.navigate("#/benchmarks?tab=create&mode=description&env=" + encodeURIComponent(envId));
      } finally {
        this.envSendBusy = false;
      }
    },

    checklistStatusLabel(status) {
      if (status === "available") return "Available";
      if (status === "partial") return "Partial";
      return "Missing";
    },

    toggleSourcePath(name) {
      this.sourcePathsOpen = { ...this.sourcePathsOpen, [name]: !this.sourcePathsOpen[name] };
    },

    isSourcePathOpen(name) {
      return !!this.sourcePathsOpen[name];
    },

    sourceLabel(name) {
      const src = (this.status?.sources || []).find((s) => s.name === name);
      return src ? src.display_name || src.name : name;
    },

    lastIndexedAt() {
      const sources = this.status?.sources || [];
      let latest = null;
      for (const src of sources) {
        if (!src.last_scanned_at) continue;
        const d = parseDate(src.last_scanned_at);
        if (d && (!latest || d > latest)) latest = d;
      }
      return latest ? latest.toISOString() : "";
    },

    // Cached GET for heavy analytics endpoints. Reuses the in-memory response
    // while (endpoint + query params + lastIndexedAt) is unchanged; cleared by
    // Rescan, Discover and write mutations via fetchJson/clearUiApiCache.
    // The server can answer with an older report. `reload` runs when the new
    // one is ready and the user is still at the same place.
    async cachedApiJson(endpoint, params, reload) {
      const url = uiApiCacheUrl(endpoint, params);
      if (readyReports.has(url)) {
        const data = readyReports.get(url);
        readyReports.delete(url);
        return data;
      }
      const key = url + "|" + (this.lastIndexedAt() || "");
      if (uiApiCache.has(key)) return uiApiCache.get(key);
      const res = await fetchOk(url);
      const data = await res.json();
      if (reload && res.headers.get("x-palinex-older")) {
        this.updateReport(url, reload);
        return data;
      }
      if (uiApiCache.size >= UI_API_CACHE_LIMIT) {
        uiApiCache.delete(uiApiCache.keys().next().value);
      }
      // Numbers still change while indexing runs, so keep nothing from it.
      if (!this.backgroundScanning() && !this.scanning) uiApiCache.set(key, data);
      return data;
    },

    async updateReport(url, reload) {
      const place = location.hash;
      this.reportsUpdating++;
      try {
        const data = await fetchJson(url + (url.includes("?") ? "&" : "?") + "fresh=1");
        if (location.hash !== place) return;
        readyReports.set(url, data);
        await reload();
      } catch {
        // The older report stays on the screen.
      } finally {
        readyReports.delete(url);
        this.reportsUpdating--;
      }
    },

    async setSourceEnabled(src, enabled) {
      if (this.sourceBusy) return;
      this.sourceBusy = src.name;
      this.sourceRemoveConfirm = "";
      const label = src.display_name || src.name;
      try {
        await fetchJson("/api/sources/" + encodeURIComponent(src.name) + "/enabled", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ enabled }),
        });
        await this.refreshAfterSourceChange();
        this.setToast(
          enabled
            ? `${label} is on. Rescan to index its newest sessions.`
            : `${label} is off. It is hidden from all analysis and will not be scanned.`
        );
      } catch (err) {
        this.setToast(`Could not change ${label}: ${err.message}`, true);
      } finally {
        this.sourceBusy = "";
      }
    },

    async removeSourceData(src) {
      if (this.sourceBusy) return;
      this.sourceBusy = src.name;
      const label = src.display_name || src.name;
      try {
        const res = await fetchJson("/api/sources/" + encodeURIComponent(src.name) + "/data", {
          method: "DELETE",
        });
        this.sourceRemoveConfirm = "";
        await this.refreshAfterSourceChange();
        this.setToast(`Removed ${pluralize(res.sessions_removed, "session")} of ${label} from Palinex.`);
      } catch (err) {
        this.setToast(`Could not remove ${label} data: ${err.message}`, true);
      } finally {
        this.sourceBusy = "";
      }
    },

    async refreshAfterSourceChange() {
      clearUiApiCache();
      this.overview = null;
      this.hourlyUsage = null;
      await Promise.all([this.loadStatus(), this.loadProjects(), this.loadDataQuality()]);
    },

    // Read `nowTick` so the label re-renders on the interval; a scan timestamp
    // says when indexing last ran, not that new sessions were found.
    lastIndexedLabel() {
      const latest = this.lastIndexedAt();
      if (!latest) return "Not scanned yet";
      void this.nowTick;
      return "Last scanned " + formatRelativeShort(latest);
    },

    ...palinexSessionView,
    markdownHtml: PalinexSession.markdown,

    isEventExpanded(seq) {
      return !!this.expandedEvents[seq];
    },

    toggleEvent(seq) {
      this.expandedEvents = { ...this.expandedEvents, [seq]: !this.expandedEvents[seq] };
    },

    fmtPercent(share) {
      if (share === null || share === undefined || Number.isNaN(Number(share))) return "—";
      return (Number(share) * 100).toFixed(1) + "%";
    },
    fmtEvolutionValue(value, metric, axis = false) {
      return formatEvolutionValue(value, metric, axis);
    },
    roleLabel,
    pluralize,
    fmtNum: formatNumber,
    fmtCompact: formatCompact,
    fmtUsd: formatUsd,
    formatShortDate,
    formatFullDate,
    formatTime,
    formatRelative,
    formatRelativeShort,
    formatDateOnly,
    formatDaysSince,
    formatBucketLabel,
    cleanBenchmarkDescription,
  };
}
