const LONG_EVENT_CHARS = 2400;

async function fetchJson(url, options) {
  const res = await fetch(url, options);
  if (!res.ok) {
    let message = res.status + " " + res.statusText;
    try {
      const text = await res.text();
      if (text) message = text.slice(0, 240);
    } catch {}
    throw new Error(message);
  }
  return res.json();
}

function escapeHtml(value) {
  return String(value)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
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

function bucketMetricValue(bucket, metric) {
  if (!bucket) return 0;
  if (metric === "sessions") return Number(bucket.sessions || 0);
  if (metric === "tokens") return Number(bucket.tokens || 0);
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
  if (metric === "tokens") return axis ? formatCompact(v) : formatNumber(Math.round(v));
  if (axis) return formatCompact(v);
  return formatNumber(Math.round(v));
}

function formatDayShort(day) {
  if (!day) return "";
  const d = new Date(day + "T00:00:00");
  if (Number.isNaN(d.getTime())) return day;
  return d.toLocaleDateString(undefined, { month: "short", day: "numeric" });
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

const MODEL_FAMILY_PALETTES = {
  claude: ["#d97706", "#ea580c", "#f59e0b", "#b45309", "#fb923c"],
  gemini: ["#2563eb", "#3b82f6", "#4f46e5", "#0284c7", "#60a5fa"],
  openai: ["#059669", "#10b981", "#16a34a", "#34d399"],
  deepseek: ["#0891b2", "#06b6d4", "#0d9488", "#22d3ee"],
  open: ["#7c3aed", "#9333ea", "#db2777", "#a855f7", "#c026d3"],
  other: ["#64748b"],
};

const FAMILY_LABELS = {
  claude: "Claude",
  gemini: "Gemini",
  openai: "OpenAI",
  deepseek: "DeepSeek",
  open: "Open",
  other: "Other",
};

function modelFamily(name) {
  const m = String(name || "").toLowerCase();
  if (/(claude|opus|sonnet|haiku|fable)/.test(m)) return "claude";
  if (/(gemini|hydrogen|neon)/.test(m)) return "gemini";
  if (/(gpt|codex)/.test(m) || /(^|[^a-z0-9])(o1|o3|o4)([^a-z0-9]|$)/.test(m)) return "openai";
  if (m.includes("deepseek")) return "deepseek";
  if (/(minimax|qwen|llama|kimi|mistral|openrouter|space-bunny|muse|beam|auto)/.test(m)) return "open";
  return "other";
}

function modelHash(name) {
  let hash = 2166136261;
  const text = String(name || "");
  for (let i = 0; i < text.length; i += 1) {
    hash ^= text.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  return hash >>> 0;
}

function familyPalette(family) {
  return MODEL_FAMILY_PALETTES[family] || MODEL_FAMILY_PALETTES.other;
}

function fallbackModelColor(name) {
  const family = modelFamily(name);
  const palette = familyPalette(family);
  const key = String(name || "Other");
  return palette[modelHash(key) % palette.length];
}

function modelColor(name) {
  return fallbackModelColor(name);
}

function familyColor(family) {
  const palette = familyPalette(family);
  return palette[0] || MODEL_FAMILY_PALETTES.other[0];
}

function familyLabel(family) {
  return FAMILY_LABELS[family] || FAMILY_LABELS.other;
}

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
  let overviewReq = 0;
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
  let hashHandler = null;
  let themeMql = null;
  let themeMqlHandler = null;

  let initialTheme = "light";
  let initialCollapsed = false;
  let initialDateRange = { kind: "all", from: "", to: "" };
  let initialCompareMode = "none";
  try {
    const savedTheme = localStorage.getItem("palinex-theme");
    if (savedTheme === "light" || savedTheme === "dark") initialTheme = savedTheme;
    initialCollapsed = localStorage.getItem("palinex-sidebar") === "collapsed";
    const savedRange = JSON.parse(localStorage.getItem("palinex-date-range") || "null");
    if (savedRange && typeof savedRange === "object") {
      initialDateRange = {
        kind: normalizeDateRangeKind(savedRange.kind),
        from: savedRange.from || "",
        to: savedRange.to || "",
      };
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
    view: "overview",

    status: null,
    statusLoading: false,
    statusError: "",

    overview: null,
    overviewLoading: false,
    overviewError: "",
    dateRange: initialDateRange,
    rangePopoverOpen: false,
    customRangeOpen: false,
    customFrom: initialDateRange.from || "",
    customTo: initialDateRange.to || "",
    compareMode: initialCompareMode,
    usageMetric: "tokens",
    chartMode: "total",
    hiddenChartModels: {},
    modelSort: "cost",
    modelFamilyFilter: "all",
    modelsExpanded: false,
    modelColorMap: {},

    projects: [],
    projectsLoaded: false,
    projectsLoading: false,
    projectsError: "",
    projectFilterQuery: "",
    projectsExpanded: false,
    sidebarProjectLimit: 6,
    projectSortKey: "estimated_cost_usd",
    projectSortDir: "desc",

    sessions: [],
    sessionsLoading: false,
    sessionsError: "",
    sessionLimit: 50,
    sessionOffset: 0,
    hasMore: false,
    loadedSessionsKey: null,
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

    searchQuery: "",
    searchState: "initial",
    searchError: "",
    lastSearchQuery: "",
    searchResults: [],
    searchSelectedIndex: 0,

    searchPaletteOpen: false,
    paletteQuery: "",
    paletteState: "initial",
    paletteError: "",
    lastPaletteQuery: "",
    paletteResults: [],
    paletteSelectedIndex: 0,

    sourcePathsOpen: {},

    dataQuality: null,
    dataQualityLoading: false,
    dataQualityError: "",
    recomputing: false,

    evolution: null,
    evolutionLoading: false,
    evolutionError: "",
    evolutionMetric: "tokens",
    evolutionBreakdown: "none",
    evolutionMode: "total",
    evolutionGranularity: "auto",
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

    benchTabOptions: [
      { key: "library", label: "Library" },
      { key: "create", label: "Create" },
      { key: "runs", label: "Live runs" },
      { key: "results", label: "Results" },
    ],
    benchCreateModeOptions: [
      { key: "description", label: "From description" },
      { key: "session", label: "From session" },
      { key: "import", label: "Import JSON/JSONL" },
    ],
    benchTab: "library",
    benchmarks: [],
    benchmarksLoading: false,
    benchmarksError: "",
    benchSelectedId: null,
    benchDetail: null,
    benchDetailLoading: false,
    benchDetailError: "",
    benchValidateBusy: false,
    benchValidateNotice: "",
    benchEditingTasks: false,
    benchTaskDrafts: {},
    benchSaveBusy: false,
    benchCreateMode: "description",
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
    arenaAddedModels: [],
    arenaModelsPool: [],
    arenaSelectedModels: {},
    arenaCustomModel: "",
    arenaAttempts: 1,
    arenaConcurrency: 2,
    arenaMaxTokens: 2048,
    arenaSpendCap: 1,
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
    leaderboardBenchmarkId: "",
    leaderboardObjective: "best_quality",
    leaderboard: null,
    leaderboardLoading: false,
    leaderboardError: "",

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

    scanning: false,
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
      if (window.matchMedia) {
        themeMql = window.matchMedia("(prefers-color-scheme: dark)");
        themeMqlHandler = (event) => {
          let saved = null;
          try {
            saved = localStorage.getItem("palinex-theme");
          } catch {}
          if (saved !== "light" && saved !== "dark") {
            const next = event.matches ? "dark" : "light";
            this.theme = next;
            document.documentElement.dataset.theme = next;
            this.$nextTick(() => {
              this.renderCharts();
              this.renderEvolutionChart();
            });
          }
        };
        if (themeMql.addEventListener) themeMql.addEventListener("change", themeMqlHandler);
      }
      await Promise.all([this.loadStatus(), this.loadProjects(), this.loadSemanticStatus()]);
      await this.applyRoute();
    },

    destroy() {
      if (hashHandler) window.removeEventListener("hashchange", hashHandler);
      if (themeMql && themeMqlHandler && themeMql.removeEventListener) {
        themeMql.removeEventListener("change", themeMqlHandler);
      }
      if (charts.observer) charts.observer.disconnect();
      if (charts.daily && !charts.daily.isDisposed()) charts.daily.dispose();
      if (charts.evolutionObserver) charts.evolutionObserver.disconnect();
      if (charts.evolution && !charts.evolution.isDisposed()) charts.evolution.dispose();
      if (searchDebounce) clearTimeout(searchDebounce);
      if (paletteDebounce) clearTimeout(paletteDebounce);
      if (semanticJobTimer) clearInterval(semanticJobTimer);
      if (arenaPollTimer) clearInterval(arenaPollTimer);
      if (abPollTimer) clearInterval(abPollTimer);
    },

    isDemoMode() {
      return /(?:^|[\\/])palinex-demo\.db$/i.test(String(this.status?.db_path || ""));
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
      });
    },

    pageTitle() {
      const titles = {
        overview: "Overview",
        projects: "Projects",
        sessions: "Sessions",
        evolution: "Evolution",
        insights: "Insights",
        opportunities: "Opportunities",
        optimizer: "Optimizer",
        benchmarks: "Benchmarks",
        environments: "Environments",
        leaderboard: "Leaderboard",
        search: "Search",
        sources: "Sources",
        settings: "Settings",
      };
      return titles[this.view] || "Palinex";
    },

    async loadStatus() {
      this.statusLoading = true;
      this.statusError = "";
      try {
        this.status = await fetchJson("/api/status");
      } catch (err) {
        this.statusError = "Could not load sources: " + err.message;
      } finally {
        this.statusLoading = false;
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

    async loadOverview() {
      const token = ++overviewReq;
      this.overviewLoading = true;
      this.overviewError = "";
      const params = dateRangeParamsFromState(this.dateRange);
      if (this.compareMode && this.compareMode !== "none") params.set("compare", this.compareMode);
      try {
        localStorage.setItem("palinex-compare", this.compareMode || "none");
      } catch {}
      const url = "/api/overview?" + params.toString();
      try {
        const data = await fetchJson(url);
        if (token !== overviewReq) return;
        this.overview = data;
        this.registerModelNames((data.top_models || []).map((m) => m.model));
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

    dateRangeResolved() {
      return resolveDateRangeDates(this.dateRange.kind, this.dateRange.from, this.dateRange.to);
    },

    dateRangeLabel() {
      const kind = normalizeDateRangeKind(this.dateRange.kind);
      return DATE_RANGE_LABELS[kind] || "All time";
    },

    dateRangeDatesLabel() {
      const resolved = this.dateRangeResolved();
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

    updateUrlWithDateRange() {
      if (!["overview", "evolution", "insights", "opportunities"].includes(this.view)) return;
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

    reloadCurrentAnalyticsView() {
      if (this.view === "overview") this.loadOverview();
      else if (this.view === "evolution") this.loadEvolution();
      else if (this.view === "insights") this.loadInsights();
      else if (this.view === "opportunities") this.loadOpportunities();
    },

    setDateRange(kind) {
      const normalized = normalizeDateRangeKind(kind);
      this.dateRange = {
        kind: normalized,
        from: normalized === "custom" ? this.customFrom : "",
        to: normalized === "custom" ? this.customTo : "",
      };
      this.rangePopoverOpen = false;
      this.customRangeOpen = false;
      this.persistDateRange();
      this.updateUrlWithDateRange();
      this.reloadCurrentAnalyticsView();
    },

    toggleRangePopover() {
      this.rangePopoverOpen = !this.rangePopoverOpen;
      if (!this.rangePopoverOpen) this.customRangeOpen = false;
    },

    openCustomRange() {
      const resolved = this.dateRangeResolved();
      this.customFrom = this.dateRange.from || resolved.from || "";
      this.customTo = this.dateRange.to || resolved.to || "";
      this.customRangeOpen = true;
    },

    applyCustomDateRange() {
      if (!this.customFrom || !this.customTo) return;
      this.dateRange = { kind: "custom", from: this.customFrom, to: this.customTo };
      this.rangePopoverOpen = false;
      this.customRangeOpen = false;
      this.persistDateRange();
      this.updateUrlWithDateRange();
      this.reloadCurrentAnalyticsView();
    },

    comparisonRangeLabel() {
      const c = this.overview?.comparison;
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
      const compare = this.compareMode && this.compareMode !== "none" ? " · comparison enabled" : "";
      const scope =
        "Scope: " +
        period +
        " · sessions started in period · tokens/cost = recorded usage in period · models, projects and tools scoped to period" +
        compare;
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
        this.registerModelNames(rows.map((s) => s.primary_model).filter(Boolean));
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
      const token = ++detailReq;
      this.selectedSessionId = id;
      this.sessionDetailLoading = true;
      this.sessionDetailError = "";
      this.selectedSession = null;
      this.expandedEvents = {};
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
        this.registerModelNames([data.session.primary_model]);
      }
      const events = Array.isArray(data.events) ? data.events : [];
      this.sessionEventTotal = Number(data.event_total ?? events.length);
      this.sessionEventOffset = Number(data.event_offset ?? 0);
      this.sessionEventsHasMore = Boolean(data.has_more_events);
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
        this.expandedEvents = {};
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
      const offset = this.sessionEventOffset + this.sessionEventLimit;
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
      let view = "overview";
      let id = null;
      const source = params.get("source") || "";
      const projectRaw = params.get("project");
      const projectId = projectRaw && /^\d+$/.test(projectRaw) ? Number(projectRaw) : null;
      const quality = params.get("quality") || "";
      const offset = Math.max(0, parseInt(params.get("offset") || "0", 10) || 0);

      if (segments.length === 0 || segments[0] === "overview") {
        view = "overview";
      } else if (segments[0] === "projects") {
        view = "projects";
      } else if (segments[0] === "sessions") {
        view = "sessions";
        if (segments[1]) {
          try {
            id = decodeURIComponent(segments[1]);
          } catch {
            id = segments[1];
          }
        }
      } else if (segments[0] === "evolution") {
        view = "evolution";
      } else if (segments[0] === "insights") {
        view = "insights";
      } else if (segments[0] === "opportunities") {
        view = "opportunities";
      } else if (segments[0] === "optimizer") {
        view = "optimizer";
      } else if (segments[0] === "benchmarks") {
        view = "benchmarks";
      } else if (segments[0] === "environments") {
        view = "environments";
      } else if (segments[0] === "leaderboard") {
        view = "leaderboard";
      } else if (segments[0] === "search") {
        view = "search";
      } else if (segments[0] === "settings") {
        view = "settings";
      } else if (segments[0] === "sources") {
        view = "sources";
      }

      const analyticsViews = ["overview", "evolution", "insights", "opportunities"];
      // URL date range takes precedence for analytical views; otherwise keep the persisted selection.
      if (analyticsViews.includes(view) && (params.get("range") || params.get("from") || params.get("to"))) {
        const kind = normalizeDateRangeKind(params.get("range") || "custom");
        this.dateRange = {
          kind,
          from: kind === "custom" ? params.get("from") || "" : "",
          to: kind === "custom" ? params.get("to") || "" : "",
        };
        this.persistDateRange();
      }

      this.view = view;
      this.sidebarMobileOpen = false;

      if (view === "sessions") {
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

      if (view === "overview") {
        this.updateUrlWithDateRange();
        if (!this.overview && !this.overviewLoading) {
          await this.loadOverview();
        } else {
          await this.$nextTick(() => {
            this.setupChartObserver();
            this.renderCharts();
          });
        }
      } else if (view === "evolution") {
        this.updateUrlWithDateRange();
        await this.loadEvolution();
      } else if (view === "insights") {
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
          const tabParam = params.get("tab") || "supporting";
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
      } else if (view === "opportunities") {
        this.opportunitySection = params.get("section") || "all";
        const oppProjectRaw = params.get("project_id");
        this.opportunityProjectId = oppProjectRaw && /^\d+$/.test(oppProjectRaw) ? Number(oppProjectRaw) : "";
        this.opportunitySource = params.get("source") || "";
        this.selectedOpportunityId = params.get("id") || null;
        this.updateUrlWithDateRange();
        await this.loadOpportunities();
      } else if (view === "optimizer") {
        const projectRaw = params.get("project_id") || params.get("project");
        this.optimizerProjectId = projectRaw && /^\d+$/.test(projectRaw) ? Number(projectRaw) : null;
        const tabParam = params.get("tab");
        this.optimizerTab = ["context", "instructions", "handoffs", "history"].includes(tabParam)
          ? tabParam
          : "context";
        const artifactParam = params.get("artifact");
        this.optimizerArtifactType = this.optimizerArtifactOptions.some((a) => a.key === artifactParam)
          ? artifactParam
          : this.defaultArtifactForTab(this.optimizerTab);
        const detailParam = params.get("detail");
        this.optimizerRequestedArtifactId = detailParam && /^\d+$/.test(detailParam) ? Number(detailParam) : null;
        if (!params.get("tab") && !params.get("detail")) this.optimizerDetail = null;
        this.optimizerNotice = "";
        await this.loadOptimizer();
      } else if (view === "benchmarks") {
        const tabParam = params.get("tab");
        this.benchTab = ["library", "create", "runs", "results"].includes(tabParam) ? tabParam : "library";
        const modeParam = params.get("mode");
        if (["description", "session", "import"].includes(modeParam)) this.benchCreateMode = modeParam;
        else this.benchCreateMode = "description";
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
        if (this.benchTab === "runs" || this.benchTab === "results") {
          tasks.push(this.loadArenaRuns());
          tasks.push(this.loadAbRuns());
        }
        if (this.benchTab === "runs") {
          tasks.push(this.loadArenaModelsPool());
          tasks.push(this.loadAbArtifacts());
          if (this.arenaActiveRunId) tasks.push(this.loadArenaRun(this.arenaActiveRunId, true));
        }
        const envParam = params.get("env");
        if (envParam && /^\d+$/.test(envParam)) {
          this.benchTab = "create";
          this.benchCreateMode = "description";
          tasks.push(this.prefillBenchmarkFromEnvironment(Number(envParam)));
        }
        await Promise.all(tasks);
      } else if (view === "leaderboard") {
        const benchParam = params.get("benchmark");
        this.leaderboardBenchmarkId = benchParam && /^\d+$/.test(benchParam) ? Number(benchParam) : "";
        const objParam = params.get("objective");
        this.leaderboardObjective = this.leaderboardObjectiveOptions.some((o) => o.key === objParam)
          ? objParam
          : "best_quality";
        await Promise.all([this.loadBenchmarks(), this.loadLeaderboard()]);
      } else if (view === "environments") {
        this.environmentsStatusFilter = params.get("status") || "";
        const projectParam = params.get("project_id") || params.get("project");
        this.environmentsProjectFilter = projectParam && /^\d+$/.test(projectParam) ? Number(projectParam) : null;
        const idParam = params.get("id");
        this.envSelectedId = idParam && /^\d+$/.test(idParam) ? Number(idParam) : null;
        await this.loadEnvironments();
        if (this.envSelectedId) await this.openEnvironmentDetail(this.envSelectedId);
      } else if (view === "sources" || view === "settings") {
        await this.loadDataQuality();
        if (!this.semanticStatus && !this.semanticLoading) {
          await this.loadSemanticStatus();
        }
      } else if (view === "search") {
        const q = params.get("q") || "";
        this.searchQuery = q;
        if (q.trim()) {
          await this.runSearch();
        } else {
          searchReq++;
          this.searchResults = [];
          this.searchState = "initial";
          this.searchError = "";
          this.lastSearchQuery = "";
          this.searchSelectedIndex = 0;
        }
      }
    },

    selectSession(id) {
      if (this.selectedSessionId === id) return;
      this.navigate(this.sessionsHash({ id }));
    },

    selectAdjacentSession(delta) {
      if (!this.sessions.length) return;
      const current = this.sessions.findIndex((s) => s.id === this.selectedSessionId);
      let next;
      if (current === -1) next = delta > 0 ? 0 : this.sessions.length - 1;
      else next = Math.min(this.sessions.length - 1, Math.max(0, current + delta));
      if (next !== current) this.selectSession(this.sessions[next].id);
    },

    backToSessionList() {
      this.navigate(this.sessionsHash({ id: null }));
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
      return String(this.sessionReturnHash).startsWith("#/opportunities") ? "Back to opportunity" : "Back to insight";
    },

    activeProjectName() {
      if (!this.sessionFilter.projectId) return "";
      const p = this.projects.find((x) => x.id === this.sessionFilter.projectId);
      return p ? p.name : "Project #" + this.sessionFilter.projectId;
    },

    openProjectSessions(projectId) {
      this.closeMobileSidebar();
      this.navigate("#/sessions?project=" + encodeURIComponent(projectId));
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
      const sorted = this.projects.slice().sort((a, b) => a.name.localeCompare(b.name));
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
      const q = this.projectFilterQuery.trim().toLowerCase();
      let list = this.projects.slice();
      if (q) {
        list = list.filter((p) => {
          const haystack = [p.name, p.root_path, p.primary_language || ""].join(" ").toLowerCase();
          return haystack.includes(q);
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
        const tokens = Number(m.input_tokens || 0) + Number(m.output_tokens || 0);
        totals.set(family, (totals.get(family) || 0) + tokens);
        grand += tokens;
      }
      if (grand <= 0) return [];
      return Array.from(totals.entries())
        .filter(([, tokens]) => tokens > 0)
        .sort((a, b) => b[1] - a[1])
        .map(([family, tokens]) => ({
          family,
          label: familyLabel(family),
          tokens,
          share: (tokens / grand) * 100,
          color: familyColor(family),
        }));
    },

    registerModelNames(names) {
      const all = new Set(Object.keys(this.modelColorMap));
      for (const name of names || []) {
        const value = String(name || "").trim();
        if (value) all.add(value);
      }
      const byFamily = new Map();
      for (const name of all) {
        const family = modelFamily(name);
        if (!byFamily.has(family)) byFamily.set(family, []);
        byFamily.get(family).push(name);
      }
      const map = {};
      for (const [family, list] of byFamily.entries()) {
        list.sort((a, b) => a.localeCompare(b));
        const palette = familyPalette(family);
        list.forEach((name, idx) => {
          map[name] = palette[idx % palette.length];
        });
      }
      this.modelColorMap = map;
    },

    modelColor(name) {
      const key = String(name || "Other");
      return this.modelColorMap[key] || fallbackModelColor(key);
    },

    modelFamily,
    familyColor,
    familyLabel,

    dailyUsageRows() {
      return this.overview?.daily_usage || [];
    },

    dailyTotals() {
      const map = new Map();
      for (const row of this.dailyUsageRows()) {
        const prev = map.get(row.day) || { day: row.day, tokens: 0, cost_usd: 0 };
        prev.tokens += Number(row.tokens || 0);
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

    chartModelNames() {
      const rows = this.dailyUsageRows();
      const totals = new Map();
      const metric = this.usageMetric;
      for (const row of rows) {
        const value = metric === "tokens" ? Number(row.tokens || 0) : Number(row.cost_usd || 0);
        totals.set(row.model, (totals.get(row.model) || 0) + value);
      }
      const sorted = Array.from(totals.entries()).sort((a, b) => b[1] - a[1]).map(([name]) => name);
      if (sorted.length <= 10) return sorted;
      return [...sorted.slice(0, 10), "Other"];
    },

    chartLegend() {
      const names = this.chartModelNames();
      return names.map((name) => ({
        name,
        color: this.modelColor(name),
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

    setUsageMetric(metric) {
      if (metric !== "tokens" && metric !== "cost") return;
      if (this.usageMetric === metric) return;
      this.usageMetric = metric;
      this.$nextTick(() => this.renderCharts());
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
      const rows = this.dailyUsageRows();
      if (rows.length === 0) return;

      if (!charts.daily || charts.daily.isDisposed() || charts.daily.getDom() !== el) {
        if (charts.daily && !charts.daily.isDisposed()) charts.daily.dispose();
        charts.daily = echarts.init(el, null, { renderer: "canvas" });
      }

      const days = Array.from(new Set(rows.map((r) => r.day))).sort();
      const legend = this.chartLegend();
      const palette = this.chartPalette();
      const metric = this.usageMetric;
      const primaryColor = cssVar("--chart-primary") || palette[0];
      const metricValue = (row) =>
        metric === "tokens" ? Number(row.tokens || 0) : Number(row.cost_usd || 0);

      let series;
      if (this.chartMode === "total") {
        const byDay = new Map();
        for (const row of rows) {
          byDay.set(row.day, (byDay.get(row.day) || 0) + metricValue(row));
        }
        series = [
          {
            name: metric === "tokens" ? "Tokens" : "Est. cost",
            type: "line",
            smooth: false,
            symbol: "none",
            showSymbol: false,
            sampling: "lttb",
            lineStyle: { width: 1.75, color: primaryColor },
            itemStyle: { color: primaryColor },
            areaStyle: { opacity: 0.14, color: primaryColor },
            emphasis: { disabled: true },
            data: days.map((day) => byDay.get(day) || 0),
          },
        ];
      } else {
        const allNames = legend.map((item) => item.name);
        const topSet = new Set(allNames.filter((name) => name !== "Other"));
        const hasOther = allNames.includes("Other");
        const values = new Map();
        for (const row of rows) {
          const modelKey = topSet.has(row.model) ? row.model : hasOther ? "Other" : null;
          if (!modelKey) continue;
          const key = row.day + "|" + modelKey;
          values.set(key, (values.get(key) || 0) + metricValue(row));
        }
        const colorByName = new Map(legend.map((item) => [item.name, item.color]));
        const visibleNames = allNames.filter((name) => this.isChartModelVisible(name));
        series = visibleNames.map((name) => {
          const color = colorByName.get(name) || primaryColor;
          return {
            name,
            type: "line",
            stack: "usage",
            smooth: false,
            symbol: "none",
            showSymbol: false,
            sampling: "lttb",
            lineStyle: { width: 1.5, color },
            itemStyle: { color },
            areaStyle: { opacity: metric === "tokens" ? 0.12 : 0.08, color },
            emphasis: { disabled: true },
            data: days.map((day) => values.get(day + "|" + name) || 0),
          };
        });
      }

      const text = cssVar("--text");
      const muted = cssVar("--text-muted");
      const grid = cssVar("--chart-grid");
      const surface = cssVar("--surface");
      const border = cssVar("--border-strong");
      const formatValue = (value) => (metric === "tokens" ? formatNumber(value) : formatUsd(value));

      const option = {
        animation: false,
        backgroundColor: "transparent",
        color: series.map((item) => item.itemStyle.color),
        grid: { left: 56, right: 18, top: 12, bottom: 28 },
        tooltip: {
          trigger: "axis",
          confine: true,
          backgroundColor: surface,
          borderColor: border,
          borderWidth: 1,
          padding: [8, 10],
          textStyle: { color: text, fontSize: 12 },
          axisPointer: { type: "line", lineStyle: { color: border } },
          formatter: (params) => {
            if (!Array.isArray(params) || params.length === 0) return "";
            const day = escapeHtml(String(params[0].axisValue ?? ""));
            const lines = [`<div style="font-weight:600;margin-bottom:4px">${day}</div>`];
            let total = 0;
            for (const p of params) {
              const value = Number(p.value || 0);
              total += value;
              const label = escapeHtml(String(p.seriesName || ""));
              lines.push(
                `<div style="display:flex;justify-content:space-between;gap:16px"><span>${p.marker || ""}${label}</span><span style="font-variant-numeric:tabular-nums">${formatValue(value)}</span></div>`
              );
            }
            if (params.length > 1) {
              lines.push(
                `<div style="border-top:1px solid ${escapeHtml(cssVar("--border"))};margin-top:4px;padding-top:4px;display:flex;justify-content:space-between;gap:16px"><span>Total</span><span style="font-variant-numeric:tabular-nums">${formatValue(total)}</span></div>`
              );
            }
            if (metric === "tokens") {
              lines.push(
                `<div style="color:${escapeHtml(muted)};font-size:11px;margin-top:4px">Tokens = input + output (cache reads excluded)</div>`
              );
            }
            return lines.join("");
          },
        },
        xAxis: {
          type: "category",
          data: days,
          boundaryGap: false,
          axisLine: { lineStyle: { color: grid } },
          axisTick: { show: false },
          axisLabel: { color: muted, fontSize: 11, hideOverlap: true, formatter: (value) => formatDayShort(value) },
        },
        yAxis: {
          type: "value",
          splitNumber: 4,
          axisLine: { show: false },
          axisTick: { show: false },
          axisLabel: {
            color: muted,
            fontSize: 11,
            formatter: (value) => (metric === "tokens" ? formatCompact(value) : "$" + Number(value).toFixed(2)),
          },
          splitLine: { lineStyle: { color: grid } },
        },
        series,
      };

      charts.daily.setOption(option, true);
    },

    onSearchInput() {
      if (searchDebounce) clearTimeout(searchDebounce);
      const q = this.searchQuery.trim();
      if (history.replaceState) {
        history.replaceState(null, "", q ? "#/search?q=" + encodeURIComponent(q) : "#/search");
      }
      if (!q) {
        searchReq++;
        this.searchResults = [];
        this.searchState = "initial";
        this.searchError = "";
        this.lastSearchQuery = "";
        this.searchSelectedIndex = 0;
        return;
      }
      this.searchState = "searching";
      searchDebounce = setTimeout(() => this.runSearch(), 250);
    },

    async runSearch() {
      const q = this.searchQuery.trim();
      if (!q) {
        this.searchResults = [];
        this.searchState = "initial";
        return;
      }
      const token = ++searchReq;
      this.searchState = "searching";
      this.searchError = "";
      try {
        const data = await fetchJson("/api/search?q=" + encodeURIComponent(q));
        if (token !== searchReq) return;
        this.searchResults = Array.isArray(data) ? data : [];
        this.lastSearchQuery = q;
        this.searchState = this.searchResults.length ? "results" : "empty";
        this.searchSelectedIndex = 0;
      } catch (err) {
        if (token !== searchReq) return;
        this.searchError = "Search failed: " + err.message;
        this.searchState = "error";
      }
    },

    clearSearch() {
      if (searchDebounce) clearTimeout(searchDebounce);
      searchReq++;
      this.searchQuery = "";
      this.searchResults = [];
      this.searchState = "initial";
      this.searchError = "";
      this.lastSearchQuery = "";
      this.searchSelectedIndex = 0;
      if (history.replaceState) history.replaceState(null, "", "#/search");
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
      if (!q) {
        paletteReq++;
        this.paletteResults = [];
        this.paletteState = "initial";
        this.paletteError = "";
        this.lastPaletteQuery = "";
        this.paletteSelectedIndex = 0;
        return;
      }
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
      try {
        const data = await fetchJson("/api/search?q=" + encodeURIComponent(q));
        if (token !== paletteReq) return;
        this.paletteResults = Array.isArray(data) ? data : [];
        this.lastPaletteQuery = q;
        this.paletteState = this.paletteResults.length ? "results" : "empty";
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

    jumpToSessionFromPalette(sessionId) {
      this.closePalette();
      this.jumpToSession(sessionId);
    },

    openSearchViewFromPalette() {
      const q = this.paletteQuery.trim();
      this.closePalette();
      this.navigate(q ? "#/search?q=" + encodeURIComponent(q) : "#/search");
    },

    async rescan() {
      if (this.scanning) return;
      this.scanning = true;
      this.scanNotice = "";
      this.scanNoticeIsError = false;
      try {
        const s = await fetchJson("/api/scan", { method: "POST" });
        let msg = `Scanned ${formatNumber(s.files_scanned)} updated file(s), ${formatNumber(s.files_skipped)} unchanged; indexed ${formatNumber(s.sessions_indexed)} session(s), ${formatNumber(s.events_indexed)} event(s).`;
        const errors = Array.isArray(s.errors) ? s.errors : [];
        if (errors.length) {
          this.scanNoticeIsError = true;
          msg += ` ${errors.length} source issue(s): ${errors.slice(0, 2).join("; ")}${errors.length > 2 ? "…" : ""}`;
        }
        this.scanNotice = msg;
        await Promise.all([this.loadStatus(), this.loadProjects()]);
        if (this.view === "overview" || this.overview) await this.loadOverview();
        if (this.view === "sessions") {
          await this.loadSessions(false);
          if (this.selectedSessionId) await this.loadSessionDetail(this.selectedSessionId);
        }
        if (this.view === "evolution") await this.loadEvolution();
        if (this.view === "insights") await this.loadInsights();
        if (this.view === "opportunities") await this.loadOpportunities();
        if (this.view === "sources" || this.dataQuality) await this.loadDataQuality();
        if (this.view === "search" && this.searchQuery.trim()) await this.runSearch();
      } catch (err) {
        this.scanNoticeIsError = true;
        this.scanNotice = "Scan failed: " + err.message;
      } finally {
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
      this.scanNotice = "";
      this.scanNoticeIsError = false;
      try {
        const s = await fetchJson("/api/projects/recompute", { method: "POST" });
        this.scanNotice = `Re-evaluated ${formatNumber(s.scanned_sessions)} sessions: ${formatNumber(s.explicit)} explicit, ${formatNumber(s.inferred)} inferred, ${formatNumber(s.unresolved)} unresolved, ${formatNumber(s.changed)} changed.`;
        await Promise.all([this.loadDataQuality(), this.loadStatus(), this.loadProjects()]);
        if (this.view === "sessions") await this.loadSessions(false);
        if (this.view === "overview" || this.overview) await this.loadOverview();
        if (this.view === "insights") await this.loadInsights();
        if (this.view === "opportunities") await this.loadOpportunities();
      } catch (err) {
        this.scanNoticeIsError = true;
        this.scanNotice = "Project link re-evaluation failed: " + err.message;
      } finally {
        this.recomputing = false;
      }
    },

    async loadEvolution() {
      const token = ++evolutionReq;
      this.evolutionLoading = true;
      this.evolutionError = "";
      const params = dateRangeParamsFromState(this.dateRange);
      params.set("metric", this.evolutionMetric);
      params.set("breakdown", this.evolutionBreakdown);
      params.set("granularity", this.evolutionGranularity);
      try {
        const data = await fetchJson("/api/evolution?" + params.toString());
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
      const top = sorted.slice(0, 8);
      const rest = sorted.slice(8);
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
      let series;
      if (!isBreakdown) {
        const item = display[0] || { values: totals, color: cssVar("--chart-primary") };
        series = [
          {
            name: "Total",
            type: "line",
            smooth: false,
            symbol: "none",
            showSymbol: false,
            lineStyle: { width: 1.75, color: item.color },
            itemStyle: { color: item.color },
            areaStyle: { opacity: 0.14, color: item.color },
            emphasis: { disabled: true },
            data: item.values,
          },
        ];
      } else {
        series = visible.map((item) => {
          const values =
            mode === "percentage"
              ? item.values.map((v, idx) => (totals[idx] > 0 ? (v / totals[idx]) * 100 : 0))
              : item.values;
          return {
            name: item.label,
            type: "line",
            stack: "evolution",
            smooth: false,
            symbol: "none",
            showSymbol: false,
            lineStyle: { width: 1.5, color: item.color },
            itemStyle: { color: item.color },
            areaStyle: { opacity: mode === "percentage" ? 0.18 : 0.12, color: item.color },
            emphasis: { disabled: true },
            data: values,
          };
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
          axisPointer: { type: "line", lineStyle: { color: border } },
          formatter: (params) => {
            if (!Array.isArray(params) || params.length === 0) return "";
            const head = escapeHtml(String(params[0].axisValue ?? ""));
            const lines = [`<div style="font-weight:600;margin-bottom:4px">${head}</div>`];
            let total = 0;
            for (const p of params) {
              const value = Number(p.value || 0);
              total += value;
              lines.push(
                `<div style="display:flex;justify-content:space-between;gap:16px"><span>${p.marker || ""}${escapeHtml(String(p.seriesName || ""))}</span><span style="font-variant-numeric:tabular-nums">${formatValue(value)}</span></div>`
              );
            }
            if (params.length > 1 && mode !== "percentage") {
              lines.push(
                `<div style="border-top:1px solid ${escapeHtml(cssVar("--border"))};margin-top:4px;padding-top:4px;display:flex;justify-content:space-between;gap:16px"><span>Total</span><span style="font-variant-numeric:tabular-nums">${formatValue(total)}</span></div>`
              );
            }
            return lines.join("");
          },
        },
        xAxis: {
          type: "category",
          data: labels,
          boundaryGap: false,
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
        const data = await fetchJson("/api/insights?" + params.toString());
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
        parts.push("baseline " + this.formatInsightMetric(finding.baseline_value, finding));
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
      const returnHash = finding
        ? this.insightsHash({ insightId: this.selectedInsightId })
        : this.view === "opportunities"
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
        const data = await fetchJson("/api/opportunities?" + params.toString());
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
        this.semanticNotice = "Rebuilt task inventory: " + (data.extracted_tasks ?? 0) + " task(s) extracted.";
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
      if (artifact) params.set("artifact", artifact);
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
      if (type === "repo_map") return "context";
      return "instructions";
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
      this.optimizerTab = tab;
      if (tab !== "history") this.optimizerArtifactType = this.defaultArtifactForTab(tab);
      this.navigate(this.optimizerHash());
    },

    setOptimizerArtifactType(type) {
      this.optimizerArtifactType = type;
      if (this.optimizerTab !== "history") {
        this.optimizerTab = this.optimizerTabForArtifact(type);
      }
      this.navigate(this.optimizerHash());
    },

    applyOptimizerRecommendation(rec) {
      if (!rec) return;
      this.optimizerArtifactType = rec.artifact_type;
      if (rec.recommended_token_budget && ["compact", "standard", "detailed"].includes(rec.recommended_token_budget)) {
        this.optimizerBudget = rec.recommended_token_budget;
      }
      this.optimizerTab = this.optimizerTabForArtifact(rec.artifact_type);
      this.optimizerNotice = "Selected recommendation: " + rec.title + ".";
      this.optimizerNoticeError = false;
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
            dry_run: false,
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
        return { type, text: line };
      });
    },

    optimizerSplitRows() {
      const rows = [];
      let pendingDel = null;
      const flush = () => {
        if (pendingDel !== null) {
          rows.push({ left: pendingDel, right: "" });
          pendingDel = null;
        }
      };
      for (const line of this.optimizerDiffLines()) {
        if (line.type === "del") {
          flush();
          pendingDel = line.text;
        } else if (line.type === "add") {
          rows.push({ left: pendingDel === null ? "" : pendingDel, right: line.text });
          pendingDel = null;
        } else {
          flush();
          rows.push({ left: line.text, right: line.type === "ctx" ? line.text : "" });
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
      if (tab && tab !== "library") params.set("tab", tab);
      if (benchmark) params.set("benchmark", String(benchmark));
      if (tab === "create" && mode && mode !== "description") params.set("mode", mode);
      const q = params.toString();
      return "#/benchmarks" + (q ? "?" + q : "");
    },

    setBenchTab(tab) {
      if (!["library", "create", "runs", "results"].includes(tab)) return;
      this.benchTab = tab;
      this.navigate(this.benchHash({ tab }));
    },

    setBenchCreateMode(mode) {
      if (!["description", "session", "import"].includes(mode)) return;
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

    async loadBenchmarkDetail(id) {
      if (!id) return;
      this.benchSelectedId = id;
      this.benchDetailLoading = true;
      this.benchDetailError = "";
      this.benchEditingTasks = false;
      this.benchTaskDrafts = {};
      this.benchValidateNotice = "";
      try {
        this.benchDetail = await fetchJson("/api/benchmarks/" + encodeURIComponent(id));
      } catch (err) {
        this.benchDetail = null;
        this.benchDetailError = "Could not load benchmark: " + err.message;
      } finally {
        this.benchDetailLoading = false;
      }
    },

    async selectBenchmark(id, tab = null) {
      this.closeMobileSidebar();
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

    taskConstraints(task) {
      const value = this.safeJsonParse(task?.constraints_json);
      return Array.isArray(value) ? value : [];
    },

    taskValidationSummary(task) {
      const report = this.safeJsonParse(task?.validation_report_json);
      if (!report) return "";
      const parts = [];
      if (report.passed !== undefined) parts.push(report.passed ? "checks passed" : "checks failed");
      if (Array.isArray(report.leakage_findings) && report.leakage_findings.length) parts.push(report.leakage_findings.length + " leakage finding(s)");
      if (Array.isArray(report.errors) && report.errors.length) parts.push(report.errors.length + " error(s)");
      return parts.join(" · ");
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
      this.benchValidateBusy = true;
      this.benchValidateNotice = "";
      try {
        const data = await fetchJson("/api/benchmarks/" + this.benchSelectedId + "/validate", { method: "POST" });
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
      this.benchCreateNotice = "Created benchmark \"" + detail.benchmark.name + "\" with " + taskCount + " task(s).";
      this.benchTab = "library";
      if (history.replaceState) history.replaceState(null, "", this.benchHash({ tab: "library", benchmark: newId }));
    },

    async prefillBenchmarkFromEnvironment(envId) {
      if (!envId) return;
      this.benchCreateMode = "description";
      try {
        const manifest = await fetchJson("/api/environments/" + encodeURIComponent(envId) + "/export");
        const draft = manifest?.benchmark_task_draft || {};
        this.benchCreateName = (manifest?.name || "Environment benchmark").trim();
        const objective = (draft.objective || "").trim();
        const verify = (draft.verify_command || manifest?.verify_cmd || "").trim();
        const language = (draft.language || manifest?.language || "").trim();
        this.benchCreateLanguage = language;
        this.benchCreateDescription = [
          objective ? "Objective: " + objective : "",
          language ? "Language: " + language : "",
          verify ? "Verify command: " + verify : "",
          draft.base_commit || manifest?.base_commit ? "Base commit: " + (draft.base_commit || manifest?.base_commit) : "",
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

    async loadArenaModelsPool() {
      const pool = new Set(this.arenaAddedModels || []);
      const configuredModel = String(this.semanticStatus?.model || "").trim();
      if (configuredModel && configuredModel !== "unconfigured") {
        pool.add(configuredModel);
      }
      if (this.overview) {
        for (const m of (this.overview.top_models || [])) {
          if (m.model && !pool.has(m.model)) pool.add(m.model);
        }
      } else {
        try {
          const data = await fetchJson("/api/overview?range=all");
          for (const m of (data.top_models || [])) {
            if (m.model) pool.add(m.model);
          }
        } catch {}
      }
      this.arenaModelsPool = Array.from(pool);
      const selected = { ...this.arenaSelectedModels };
      for (const model of this.arenaModelsPool) {
        if (selected[model] === undefined) selected[model] = this.arenaSelectedModels[model] || false;
      }
      this.arenaSelectedModels = selected;
    },

    addArenaCustomModel() {
      const raw = String(this.arenaCustomModel || "").trim();
      if (!raw) return;
      const models = raw.split(",").map((s) => s.trim()).filter(Boolean);
      this.arenaAddedModels = Array.from(new Set([...(this.arenaAddedModels || []), ...models]));
      this.arenaCustomModel = "";
      this.loadArenaModelsPool();
    },

    toggleArenaModel(model) {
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
          max_output_tokens: Number(this.arenaMaxTokens) || 1024,
          spend_limit_usd: Number(this.arenaSpendCap) > 0 ? Number(this.arenaSpendCap) : null,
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
      return (this.arenaRuns || []).filter((r) => ["completed", "cancelled", "failed"].includes(r.status));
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
          max_output_tokens: Number(this.arenaMaxTokens) || 1024,
          spend_limit_usd: Number(this.arenaSpendCap) > 0 ? Number(this.arenaSpendCap) : null,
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

    arenaMatrixCell(taskId, model) {
      return (this.arenaDetail?.matrix || []).find((c) => c.task_id === taskId && c.model === model) || null;
    },

    arenaCellState(cell) {
      if (!cell) return "pending";
      if (Number(cell.running) > 0) return "running";
      if (Number(cell.passed) > 0) return "passed";
      if (Number(cell.attempts) === 0) return "pending";
      return "failed";
    },

    arenaCellSymbol(cell) {
      const state = this.arenaCellState(cell);
      if (state === "passed") return "✓";
      if (state === "failed") return "✗";
      return "…";
    },

    arenaCellTitle(task, model) {
      const cell = this.arenaMatrixCell(task.id, model);
      if (!cell) return model + ": not started";
      const parts = [model + ": " + this.arenaCellState(cell)];
      parts.push(cell.attempts + " attempt(s), " + cell.passed + " passed");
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

    // ---- Leaderboard ----

    async loadLeaderboard() {
      this.leaderboardLoading = true;
      this.leaderboardError = "";
      const params = new URLSearchParams();
      if (this.leaderboardBenchmarkId) params.set("benchmark_id", String(this.leaderboardBenchmarkId));
      if (this.leaderboardObjective) params.set("objective", this.leaderboardObjective);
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

    leaderboardHash() {
      const params = new URLSearchParams();
      if (this.leaderboardBenchmarkId) params.set("benchmark", String(this.leaderboardBenchmarkId));
      if (this.leaderboardObjective && this.leaderboardObjective !== "best_quality") params.set("objective", this.leaderboardObjective);
      const q = params.toString();
      return "#/leaderboard" + (q ? "?" + q : "");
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
        this.environmentsDiscoverNotice = "Discovery complete: " + (data.candidates || []).length + " candidate(s) found, " + data.upserted + " upserted.";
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
      try {
        const detail = await fetchJson("/api/environments/" + encodeURIComponent(id));
        this.envDetail = detail;
        this.envEditBaseCommit = detail.base_commit || "";
        this.envEditVerifyCmd = detail.verify_cmd || "";
      } catch (err) {
        this.envDetail = null;
        this.envDetailError = "Could not load environment: " + err.message;
      } finally {
        this.envDetailLoading = false;
      }
    },

    closeEnvironmentDrawer() {
      this.envSelectedId = null;
      this.envDetail = null;
      this.envPreflightResult = null;
      this.envExportJson = "";
      this.envNotice = "";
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
        this.closeMobileSidebar();
        this.navigate("#/benchmarks?tab=create&mode=description&env=" + encodeURIComponent(this.envSelectedId));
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

    lastIndexedLabel() {
      const sources = this.status?.sources || [];
      let latest = null;
      for (const src of sources) {
        if (!src.last_scanned_at) continue;
        const d = parseDate(src.last_scanned_at);
        if (d && (!latest || d > latest)) latest = d;
      }
      if (!latest) return "Not scanned yet";
      return "Indexed " + formatRelativeShort(latest.toISOString());
    },

    isToolEvent(ev) {
      return ev.event_type === "tool_use" || ev.event_type === "tool_result" || ev.role === "tool";
    },

    isEventExpanded(seq) {
      return !!this.expandedEvents[seq];
    },

    toggleEvent(seq) {
      this.expandedEvents = { ...this.expandedEvents, [seq]: !this.expandedEvents[seq] };
    },

    isLongEvent(ev) {
      return !!ev.content && ev.content.length > LONG_EVENT_CHARS;
    },

    displayEventContent(ev) {
      const content = ev.content || "";
      if (this.isLongEvent(ev) && !this.isEventExpanded(ev.seq)) {
        return content.slice(0, LONG_EVENT_CHARS) + "\n…";
      }
      return content;
    },

    eventPreview(ev) {
      const line = (ev.content || "").trim().split(/\r?\n/)[0] || "";
      return line.length > 80 ? line.slice(0, 80) + "…" : line;
    },

    fmtPercent(share) {
      if (share === null || share === undefined || Number.isNaN(Number(share))) return "—";
      return (Number(share) * 100).toFixed(1) + "%";
    },
    fmtEvolutionValue(value, metric, axis = false) {
      return formatEvolutionValue(value, metric, axis);
    },
    roleLabel,
    fmtNum: formatNumber,
    fmtCompact: formatCompact,
    fmtUsd: formatUsd,
    formatShortDate,
    formatFullDate,
    formatTime,
    formatRelative,
    formatDateOnly,
    formatDaysSince,
    formatBucketLabel,
  };
}
