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

function overviewRangeParams(range) {
  if (range !== "7d" && range !== "30d" && range !== "90d") {
    return { from: null, to: null };
  }
  const days = range === "7d" ? 7 : range === "30d" ? 30 : 90;
  const now = new Date();
  const today = new Date(Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), now.getUTCDate()));
  const from = new Date(today.getTime());
  from.setUTCDate(from.getUTCDate() - (days - 1));
  return { from: isoDayUTC(from), to: isoDayUTC(today) };
}

function formatDayShort(day) {
  if (!day) return "";
  const d = new Date(day + "T00:00:00");
  if (Number.isNaN(d.getTime())) return day;
  return d.toLocaleDateString(undefined, { month: "short", day: "numeric" });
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
  const charts = { daily: null, observer: null, observedEl: null };
  let searchDebounce = null;
  let paletteDebounce = null;
  let searchReq = 0;
  let paletteReq = 0;
  let sessionsReq = 0;
  let detailReq = 0;
  let overviewReq = 0;
  let hashHandler = null;
  let themeMql = null;
  let themeMqlHandler = null;

  let initialTheme = "light";
  let initialCollapsed = false;
  try {
    const savedTheme = localStorage.getItem("palinex-theme");
    if (savedTheme === "light" || savedTheme === "dark") initialTheme = savedTheme;
    initialCollapsed = localStorage.getItem("palinex-sidebar") === "collapsed";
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
    overviewRange: "all",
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
    },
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
            this.$nextTick(() => this.renderCharts());
          }
        };
        if (themeMql.addEventListener) themeMql.addEventListener("change", themeMqlHandler);
      }
      await Promise.all([this.loadStatus(), this.loadProjects()]);
      await this.applyRoute();
    },

    destroy() {
      if (hashHandler) window.removeEventListener("hashchange", hashHandler);
      if (themeMql && themeMqlHandler && themeMql.removeEventListener) {
        themeMql.removeEventListener("change", themeMqlHandler);
      }
      if (charts.observer) charts.observer.disconnect();
      if (charts.daily && !charts.daily.isDisposed()) charts.daily.dispose();
      if (searchDebounce) clearTimeout(searchDebounce);
      if (paletteDebounce) clearTimeout(paletteDebounce);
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
      this.$nextTick(() => this.renderCharts());
    },

    pageTitle() {
      const titles = {
        overview: "Overview",
        projects: "Projects",
        sessions: "Sessions",
        search: "Search",
        sources: "Sources",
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
      const range = overviewRangeParams(this.overviewRange);
      const params = new URLSearchParams();
      if (range.from) params.set("from", range.from);
      if (range.to) params.set("to", range.to);
      const url = "/api/overview" + (params.toString() ? "?" + params.toString() : "");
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

    setOverviewRange(range) {
      if (range !== "7d" && range !== "30d" && range !== "90d" && range !== "all") return;
      if (this.overviewRange === range) return;
      this.overviewRange = range;
      this.loadOverview();
    },

    overviewScopeNote() {
      const labels = { "7d": "Last 7 days", "30d": "Last 30 days", "90d": "Last 90 days", all: "All time" };
      const label = labels[this.overviewRange] || "All time";
      let period = label;
      if (this.overviewRange !== "all") {
        const range = overviewRangeParams(this.overviewRange);
        if (range.from && range.to) period = `${label} (${range.from} to ${range.to})`;
      }
      const scope = "Scope: " + period + " · summary, usage, models, projects and tools";
      return this.overviewLoading && this.overview ? scope + " · updating…" : scope;
    },

    async loadSessions(resetScroll = false) {
      const token = ++sessionsReq;
      this.sessionsLoading = true;
      this.sessionsError = "";
      const params = new URLSearchParams({ limit: String(this.sessionLimit), offset: String(this.sessionOffset) });
      if (this.sessionFilter.source) params.set("source", this.sessionFilter.source);
      if (this.sessionFilter.projectId) params.set("project_id", String(this.sessionFilter.projectId));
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

    sessionsHash({ id = null, source = this.sessionFilter.source, projectId = this.sessionFilter.projectId, offset = this.sessionOffset } = {}) {
      const params = new URLSearchParams();
      if (source) params.set("source", source);
      if (projectId) params.set("project", String(projectId));
      if (offset > 0) params.set("offset", String(offset));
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
      } else if (segments[0] === "search") {
        view = "search";
      } else if (segments[0] === "sources") {
        view = "sources";
      }

      this.view = view;
      this.sidebarMobileOpen = false;
      this.sessionFilter.source = source;
      this.sessionFilter.projectId = projectId;
      this.sessionOffset = offset;

      if (view === "sessions") {
        this.selectedSessionId = id;
        const key = `${source}|${projectId ?? ""}|${offset}`;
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

      this.selectedSessionId = null;
      this.selectedSession = null;
      detailReq++;

      if (view === "overview") {
        if (!this.overview && !this.overviewLoading) {
          await this.loadOverview();
        } else {
          await this.$nextTick(() => {
            this.setupChartObserver();
            this.renderCharts();
          });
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
      this.navigate(this.sessionsHash({ id: null, source: this.sessionFilter.source, projectId: this.sessionFilter.projectId, offset: 0 }));
    },

    clearProjectFilter() {
      this.navigate(this.sessionsHash({ id: null, projectId: null, offset: 0 }));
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
        if (this.view === "search" && this.searchQuery.trim()) await this.runSearch();
      } catch (err) {
        this.scanNoticeIsError = true;
        this.scanNotice = "Scan failed: " + err.message;
      } finally {
        this.scanning = false;
      }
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

    roleLabel,
    fmtNum: formatNumber,
    fmtCompact: formatCompact,
    fmtUsd: formatUsd,
    formatShortDate,
    formatFullDate,
    formatTime,
    formatRelative,
  };
}
