// Dashboard logic without a browser. Run: node --test tests/ui/app.test.mjs
import assert from "node:assert/strict";
import fs from "node:fs";
import test from "node:test";
import vm from "node:vm";

const read = (file) => fs.readFileSync(new URL(`../../ui/${file}`, import.meta.url), "utf8");
const html = read("index.html");

function load(storage = {}) {
  const context = vm.createContext({
    console,
    URLSearchParams,
    Intl,
    setTimeout,
    clearTimeout,
    setInterval: () => 0,
    clearInterval: () => {},
    localStorage: {
      getItem: (key) => storage[key] ?? null,
      setItem: (key, value) => (storage[key] = String(value)),
    },
    location: { hash: "" },
    history: {},
    document: { getElementById: () => null, documentElement: { dataset: {} }, querySelector: () => null },
    getComputedStyle: () => ({ getPropertyValue: () => "" }),
  });
  context.window = context;
  vm.runInContext(read("app.js"), context);
  return context;
}

function app(overview, storage) {
  const component = load(storage).palinexApp();
  component.$nextTick = () => Promise.resolve();
  component.overview = overview;
  return component;
}

const day = (source, model, date, tokens, cache, cost) => ({
  source,
  model,
  day: date,
  tokens,
  cache_tokens: cache,
  cost_usd: cost,
});

test("the time step follows the length of the period", () => {
  const { stepForDays } = load();
  assert.equal(stepForDays([]), "daily");
  assert.equal(stepForDays(["2026-01-01", "2026-04-02"]), "daily");
  assert.equal(stepForDays(["2026-01-01", "2026-04-03"]), "weekly");
  assert.equal(stepForDays(["2025-01-01", "2026-12-01"]), "monthly");
});

test("bars stack to the total and lines start at zero", () => {
  const { chartSeries } = load();
  const series = { name: "a", color: "#fff", data: [1, 2] };
  assert.equal(chartSeries("bars", series).type, "bar");
  assert.equal(chartSeries("bars", series).stack, "usage");
  assert.equal(chartSeries("lines", series).type, "line");
  assert.equal(chartSeries("lines", series).stack, undefined);
  assert.equal(chartSeries("lines", { ...series, share: true }).stack, "usage");
});

test("usage is summed per agent, with cached tokens, largest first", () => {
  const ui = app({
    daily_usage: [
      day("codex_cli", "gpt-5.5", "2026-01-01", 10, 90, 1),
      day("claude_code", "claude-opus-5-5", "2026-01-01", 5, 45, 3),
      day("claude_code", "claude-haiku-5-5", "2026-01-02", 5, 0, 1),
    ],
  });
  const agents = ui.usageAgents();
  assert.deepEqual(
    Array.from(agents, (a) => [a.source, a.models, a.tokens, a.cost]),
    [
      ["claude_code", 2, 55, 4],
      ["codex_cli", 1, 100, 1],
    ],
  );
  ui.usageMetric = "tokens";
  assert.equal(ui.usageAgents()[0].source, "codex_cli");
});

test("days without usage appear as empty", () => {
  const ui = app({ daily_usage: [] });
  assert.deepEqual([...ui.filledBuckets(["2026-01-01", "2026-01-04"], "daily")], [
    "2026-01-01",
    "2026-01-02",
    "2026-01-03",
    "2026-01-04",
  ]);
  assert.deepEqual([...ui.filledBuckets(["2025-11", "2026-01"], "monthly")], ["2025-11", "2025-12", "2026-01"]);
});

test("a run summary shows which models a router chose", () => {
  const ui = app(null);
  const row = (model, status, cost, ms, served) => ({ model, status, cost_usd: cost, latency_ms: ms, served_model: served });
  ui.arenaDetail = {
    run: { models: ["auto", "x/y"] },
    results: [
      row("auto", "passed", 0.1, 1000, "a/fast"),
      row("auto", "passed", 0.2, 3000, "a/fast"),
      row("auto", "failed", 0.3, 2000, "a/big"),
      row("auto", "error", 0, 0, null),
      row("x/y", "passed", 1, 500, "x/y"),
    ],
  };
  const [auto, fixed] = ui.arenaModelSummary();
  assert.equal(auto.served, "fast ×2, big ×1");
  assert.deepEqual([auto.passed, auto.runs, auto.errors, auto.seconds], [2, 4, 1, 2]);
  assert.equal(fixed.served, "");
});

test("the verdict names the winner and what it costs", () => {
  const ui = app(null);
  const row = (model, status, cost, ms) => ({ model, status, cost_usd: cost, latency_ms: ms });
  const run = (results, status = "completed") => ({
    run: { models: ["a/slow", "a/quick"], status, attempts_per_task: 1 },
    tasks: [{ id: 1 }, { id: 2 }],
    results,
  });
  const good = [row("a/slow", "passed", 0.1, 4000), row("a/slow", "passed", 0.1, 4000)];

  const clear = ui.runVerdict(run([...good, row("a/quick", "passed", 0.01, 1000), row("a/quick", "failed", 0.01, 1000)]));
  assert.equal(clear.headline, "slow did best: 2 of 2 passed.");
  assert.match(clear.detail, /quick was the fastest/);
  assert.match(clear.detail, /quick came close with 1 of 2, for 10 times less money/);
  const worse = ui.runVerdict(run([...good, row("a/quick", "failed", 0.01, 5000), row("a/quick", "failed", 0.01, 5000)]));
  assert.match(worse.detail, /slow cost 10 times as much as quick, which passed 0 of 2/);
  assert.match(clear.note, /can be chance/);

  const tie = ui.runVerdict(run([...good, row("a/quick", "passed", 0.01, 1000), row("a/quick", "passed", 0.01, 1000)]));
  assert.equal(tie.headline, "All models scored the same (2 of 2). quick cost the least.");

  // No winner while it runs, and none from a run that stopped halfway without saying so.
  assert.equal(ui.runVerdict(run(good, "running")).headline, "");
  assert.match(ui.runVerdict(run([...good, row("a/quick", "passed", 0.01, 1000)])).note, /stopped early/);
});

test("a long command is shortened to the part that matters", () => {
  const ui = app(null);
  const short = (text) => ui.shortCommand(text);
  assert.equal(short("cargo test"), "cargo test");
  assert.equal(short('cd "C:/x y" && uv run pytest tests/a.py 2>&1 | tail -6'), "uv run pytest tests/a.py");
  assert.equal(short("cmd /c 'call \"C:\\VC\\vcvars64.bat\" >nul && cargo clippy --all-targets'"), "cargo clippy --all-targets");
  assert.equal(short("S=/tmp/x; npm test 2>&1"), "npm test");
  assert.equal(short("git status"), "git status");
  assert.equal(short(null), "—");
});

test("a replay shows each answer at its recorded time", () => {
  const ui = app(null);
  ui.view = "experiments";
  const row = (model, task_id, status, ms) => ({ model, task_id, attempt: 1, status, latency_ms: ms, cost_usd: 0.01 });
  ui.arenaDetail = {
    run: { models: ["a/slow", "a/quick"], status: "completed", attempts_per_task: 1 },
    tasks: [{ id: 1 }, { id: 2 }],
    results: [row("a/slow", 1, "passed", 8000), row("a/slow", 2, "failed", 2000), row("a/quick", 1, "passed", 1000), row("a/quick", 2, "passed", 1000)],
  };
  assert.equal(ui.raceLength(), 10);
  ui.racePlaying = true;
  ui.raceClock = 2;
  const states = () => Array.from(ui.raceLanes(), (l) => Array.from(l.cells, (c) => c.state).join(" "));
  assert.deepEqual(states(), ["running pending", "passed passed"]);
  assert.equal(ui.raceLanes()[1].place, 1);
  // Home shows its own run, with nothing left open when a run has ended early.
  ui.view = "home";
  ui.homeRace = { run: { models: ["a/slow", "a/quick"], status: "cancelled", concurrency: 2 }, tasks: [{ id: 1 }], results: [row("a/slow", 1, "passed", 1)] };
  ui.racePlaying = false;
  assert.deepEqual(states(), ["passed", "pending"]);
  ui.view = "experiments";
  ui.racePlaying = true;
  ui.raceClock = 10;
  assert.deepEqual(states(), ["passed failed", "passed passed"]);
  assert.equal(ui.raceLanes()[0].place, 2);
});

test("an agent that cannot start does not spoil the comparison", () => {
  const ui = app(null);
  const row = (model, status, cost, error) => ({ model, status, cost_usd: cost, latency_ms: 1000, error_message: error });
  const verdict = ui.runVerdict({
    run: { models: ["claude-code:claude-opus-5-5", "vibe:small", "codex:gpt"], status: "partially_completed", attempts_per_task: 1 },
    tasks: [{ id: 1 }],
    results: [row("claude-code:claude-opus-5-5", "passed", 0.5), row("vibe:small", "passed", 0.01), row("codex:gpt", "error", 0, "Codex: Your API key has reached its spend limit.")],
  });
  assert.equal(verdict.headline, "All models scored the same (1 of 1). Vibe small cost the least.");
  assert.match(verdict.note, /Codex gpt gave no answer: Your API key has reached its spend limit\./);
});

test("agents come first in the picker, and need permission", async () => {
  const ui = app(null);
  ui.arenaProviders = { fireworks_configured: true, curated_models: [{ id: "auto", provider: "fireworks" }] };
  ui.harnesses = [{ id: "opencode", name: "OpenCode", models: [{ id: "opencode:x/y/glm", sessions: 3 }] }];
  await ui.loadArenaModelsPool();
  assert.deepEqual(Array.from(ui.modelGroups(), (g) => g.name), ["OpenCode", "Models without an agent"]);
  assert.equal(ui.shortModel("opencode:x/y/glm"), "OpenCode glm");
  assert.equal(ui.shortModel("claude-code:claude-opus-5-5"), "Claude Code opus-5-5");
  assert.equal(ui.modelHint("opencode:x/y/glm"), "3 sessions in 90 days");
  assert.equal(ui.isValidArenaModelSlug("codex:gpt-6"), true);
  assert.equal(ui.isValidArenaModelSlug("codex:gpt 6; rm"), false);
  ui.runPick = 5;
  ui.arenaSelectedModels = { auto: true };
  assert.equal(ui.needsLocalExec(), false);
  ui.arenaSelectedModels = { "opencode:x/y/glm": true };
  assert.equal(ui.needsLocalExec(), true);
});

test("Trends compares a period with an earlier one", async () => {
  const ui = app(null);
  const asked = [];
  ui.cachedApiJson = async (path, params) => {
    asked.push(params.toString());
    return { comparison: { changes: [{ key: "s", current: 30, previous: 20 }] } };
  };
  await ui.loadTrendComparison();
  assert.equal(ui.trendComparison, null); // All time has nothing before it.
  ui.dateRange = { kind: "30d", from: "", to: "" };
  await ui.loadTrendComparison();
  assert.match(asked[0], /compare=previous/);
  assert.equal(ui.comparisonChange(ui.trendComparison.changes[0]), "▲ 50%");
  assert.equal(ui.comparisonChange({ current: 5, previous: 0 }), "new");
  assert.equal(ui.comparisonChange({ current: 90, previous: 100 }), "▼ 10%");
  assert.doesNotMatch(ui.currentOverviewParams().toString(), /compare/);
});

test("the recorded example matches the published results", () => {
  const ui = app(null);
  const published = JSON.parse(fs.readFileSync(new URL("../../examples/agents/results.json", import.meta.url), "utf8"));
  const example = JSON.parse(read("example-run.json"));
  assert.equal(example.results.length, published.results.length);
  for (const m of ui.arenaModelSummary(example)) {
    const rows = published.results.filter((r) => r.agent === m.model);
    assert.equal(m.passed, rows.filter((r) => r.status === "passed").length);
    assert.ok(Math.abs(m.cost - rows.reduce((sum, r) => sum + r.cost_usd, 0)) < 1e-4);
  }
});

test("Doctor lists each problem once, the urgent ones first", () => {
  const ui = app(null);
  ui.projects = [{ id: 7, name: "shop" }];
  const rec = (id, state, failed, command) => ({
    recommendation_id: id,
    category: "verification_friction",
    state,
    project_id: 7,
    baseline_metric: { command, failure_count: failed, success_count: 10 },
    observed_impact: "`" + command + "` failed 2 time(s) in project #7.",
    evidence_refs: ["event:1", "note"],
  });
  const diag = (category, severity) => ({ category, severity, title: "T", summary: "3 session(s)", evidence_refs: [] });
  const items = ui.doctorItems(
    [rec("a", "observed", 1, "make lint"), rec("b", "actionable", 2, "make test")],
    [diag("verification_friction", "high"), diag("output_truncation", "medium")],
  );
  assert.deepEqual(Array.from(items, (i) => i.level), ["fix", "watch", "watch"]);
  assert.equal(items[0].title, "make test failed 2 of 12 times");
  assert.equal(items[0].project, "shop");
  assert.deepEqual([...items[0].refs], ["event:1"]);
  assert.equal(ui.plainText("`x` failed 1 time(s) in project #7, 2 pass(es)"), "x failed 1 time in shop, 2 passes");
});

test("Doctor asks for action only on recent problems, and offers only proven commands", () => {
  const ui = app(null);
  const setup = (id, daysAgo, command, worked) => ({
    recommendation_id: id,
    category: "recurring_setup_failure",
    state: "actionable",
    baseline_metric: {
      failure_signature: "ENOENT",
      occurrence_count: 4,
      latest_observation_at: new Date(Date.now() - daysAgo * 86400000).toISOString(),
      supporting_sessions: ["a", "b"],
      recovery_recipe: { command, successful_observations: worked },
    },
  });
  const items = ui.doctorItems([setup("old", 90, "npm ci", 3), setup("new", 2, "npm ci", 3), setup("once", 1, "ls", 1)], []);
  assert.deepEqual(Array.from(items, (i) => [i.key, i.level]), [["rec-new", "fix"], ["rec-once", "fix"], ["rec-old", "watch"]]);
  assert.match(items[0].fix, /npm ci/);
  assert.doesNotMatch(items[1].fix, /ls/);
  assert.equal(ui.lastObjective({ last_objective: "<task-notification> x" }), "");
});

test("a test starts with tasks chosen and asks before it runs code", async () => {
  const ui = app(null);
  ui.arenaProviders = { fireworks_configured: true, curated_models: [] };
  ui.arenaModelsPool = ["auto"];
  ui.arenaSelectedModels = { auto: true };
  ui.benchmarks = [{ id: 5, name: "Mine", task_count: 2, origin: "derived" }];
  ui.syncRunPick();
  assert.equal(ui.runPick, "python");
  assert.equal(ui.runSummary(), "5 requests · stops at $2.00");
  await ui.startTest();
  assert.equal(ui.execConfirmOpen, true);
  ui.benchSelectedId = 5;
  ui.syncRunPick();
  assert.equal(ui.runPick, 5);
  assert.equal(ui.needsLocalExec(), false);
});

test("the model list offers the Nexus router first", async () => {
  const ui = app(null);
  ui.arenaProviders = {
    fireworks_configured: true,
    curated_models: [
      { id: "auto", provider: "fireworks", label: "Nexus router" },
      { id: "accounts/fireworks/models/glm-5p3", provider: "fireworks", label: "" },
    ],
  };
  await ui.loadArenaModelsPool();
  assert.deepEqual([...ui.arenaFireworksModels()], ["auto", "accounts/fireworks/models/glm-5p3"]);
});

test("only a period that has a button is restored", () => {
  const saved = (kind) => ({ "palinex-date-range": JSON.stringify({ kind }) });
  assert.equal(app(null, saved("30d")).dateRange.kind, "30d");
  assert.equal(app(null, saved("previous_month")).dateRange.kind, "all");
});

test("searching filters projects by name and folder", () => {
  const ui = app(null);
  ui.projects = [
    { id: 1, name: "alpha", root_path: "/work/one" },
    { id: 2, name: "beta", root_path: "/work/two" },
  ];
  ui.openSearch("ALPHA");
  assert.deepEqual([...ui.filteredProjects()].map((p) => p.id), [1]);
  ui.openSearch("two");
  assert.deepEqual([...ui.filteredProjects()].map((p) => p.id), [2]);
  ui.openSearch(null);
  assert.equal(ui.filteredProjects().length, 2);
});

const agent = (name, more = {}) => ({ name, display_name: name, detected: true, enabled: true, sessions: 0, last_scanned_at: null, ...more });

function firstRun(scan, sources, storage) {
  const ui = app({ total_sessions: 0 }, storage);
  ui.projects = [];
  ui.projectsLoaded = true;
  ui.status = { background_scan: { scanning: false, first_scan: true, last_error: null, ...scan }, sources };
  return ui;
}

test("Home waits for the end of the first scan, and not for later scans", () => {
  const ui = firstRun({ scanning: true }, [agent("claude", { sessions: 70 })]);
  // Part of the history is already in the database.
  ui.overview = { total_sessions: 70 };
  ui.projects = [{ id: 1 }];
  assert.equal(ui.isFirstRun(), false);
  assert.equal(ui.showFirstRun(), true);
  ui.status.background_scan.scanning = false;
  assert.equal(ui.showFirstRun(), false);
  ui.status.background_scan = { scanning: true, first_scan: false };
  assert.equal(ui.showFirstRun(), false);
});

test("the first scan shows its progress for each agent", () => {
  const ui = firstRun({ scanning: true }, []);
  const states = [
    [agent("a", { sessions: 1200, last_scanned_at: "2026-01-05T10:00:00Z" }), "1,200 sessions"],
    [agent("b", { sessions: 1 }), "reading, 1 session"],
    [agent("c"), "waiting"],
    [agent("d", { detected: false }), "not found"],
    [agent("e", { enabled: false }), "off"],
  ];
  ui.status.sources = states.map(([source]) => source);
  for (const [source, text] of states) assert.equal(ui.firstRunState(source), text);
  assert.match(ui.firstRunTitle(), /^Reading/);
  assert.match(ui.firstRunText(), /^1,201 sessions read so far/);
  ui.status.background_scan.scanning = false;
  assert.equal(ui.firstRunState(agent("c")), "found");
});

test("the first screen tells no agents, no scan and a failed scan apart", () => {
  assert.equal(firstRun({}, [agent("a", { detected: false })]).firstRunTitle(), "No agent history found yet");
  assert.equal(firstRun({}, [agent("a")]).firstRunTitle(), "No sessions read yet");
  const failed = firstRun({ last_error: "disk is full" }, [agent("a")]);
  assert.match(failed.firstRunTitle(), /could not read/);
  assert.equal(failed.firstRunText(), "disk is full");
});

/** The page after a poll finds that the startup scan ended. */
async function endOfScan(scan) {
  const context = load();
  const ui = context.palinexApp();
  ui.status = { background_scan: { scanning: true, first_scan: true }, sources: [] };
  const calls = [];
  for (const name of ["loadProjects", "refreshCurrentViewData", "loadDoctorCount"]) ui[name] = async () => calls.push(name);
  context.fetch = async () => ({ ok: true, json: async () => ({ background_scan: { scanning: false, first_scan: true, ...scan }, sources: [] }) });
  await ui.pollBackgroundScan();
  ui.dismissToast = () => {};
  return { ui, calls };
}

test("the end of a startup scan loads the results, and a failed one says so", async () => {
  const good = await endOfScan({ last_error: null });
  assert.deepEqual(good.calls, ["loadProjects", "refreshCurrentViewData", "loadDoctorCount"]);
  assert.equal(good.ui.scanNoticeIsError, false);
  const bad = await endOfScan({ last_error: "disk is full" });
  assert.equal(bad.ui.scanNoticeIsError, true);
  assert.equal(bad.ui.scanNotice, "Scan failed: disk is full");
});

test("a scan cannot start during another, and a refusal is readable", async () => {
  const context = load();
  const ui = context.palinexApp();
  let posts = 0;
  context.fetch = async (url, options) => {
    if (options?.method === "POST") {
      posts++;
      return { ok: false, status: 409, statusText: "Conflict", text: async () => '{"error":"A scan is already in progress."}' };
    }
    return { ok: true, json: async () => ({ background_scan: { scanning: false }, sources: [] }) };
  };
  ui.status = { background_scan: { scanning: true }, sources: [] };
  await ui.rescan();
  assert.equal(posts, 0);
  // Another tab can start a scan that this page does not know about.
  ui.status.background_scan.scanning = false;
  await ui.rescan();
  assert.equal(posts, 1);
  assert.equal(ui.scanNotice, "Scan failed: A scan is already in progress.");
  assert.equal(ui.scanning, false);
});

test("the guide connects only the agents on this computer", () => {
  const ui = firstRun({}, [agent("claude_code"), agent("codex_cli", { detected: false })]);
  const commands = [{ source: "claude_code", command: "claude" }, { source: "codex_cli", command: "codex" }];
  ui.status.agent_commands = commands;
  assert.deepEqual([...ui.agentCommands()], [commands[0]]);
  ui.status.sources[0].enabled = false;
  assert.equal(ui.agentCommands().length, 0);
});

test("a stopped WSL system can be started and read, and says if it was read before", async () => {
  const context = load();
  const ui = context.palinexApp();
  const ubuntu = { name: "Ubuntu", running: false };
  ui.status = {
    background_scan: { scanning: false }, wsl: [ubuntu, { name: "Debian", running: true }],
    sources: [agent("claude_code", { root_path: "C:\\Users\\ann\\.claude\\projects" })],
  };
  assert.deepEqual([...ui.stoppedWsl()], [ubuntu]);
  assert.match(ui.wslState(ubuntu), /Not read yet/);
  ui.status.sources[0].root_path += "\n\\\\wsl.localhost\\Ubuntu\\home\\ann\\.claude\\projects";
  assert.equal(ui.wslWasRead(ubuntu), true);
  assert.equal(ui.wslWasRead({ name: "Ubuntu-24.04" }), false);

  let posted;
  context.fetch = async (url, options) => {
    if (options?.method === "POST") posted = url;
    return { ok: false, status: 500, statusText: "", text: async () => "" };
  };
  await ui.rescan("Ubuntu 24");
  assert.equal(posted, "/api/scan?wsl=Ubuntu%2024");
});

test("the guide shows until it is hidden, and stays hidden", () => {
  const storage = {};
  const ui = app(null, storage);
  assert.equal(ui.guideOn, true);
  ui.setGuide(false);
  assert.equal(app(null, storage).guideOn, false);
  ui.setGuide(true);
  assert.equal(app(null, storage).guideOn, true);
});

test("every function the page calls exists", () => {
  const context = load();
  const component = context.palinexApp();
  const known = new Set(Object.keys(component));
  const globals = new Set(
    "if for while switch catch return function String Number Boolean Array Object Math JSON Date Set Map encodeURIComponent".split(" "),
  );
  const missing = new Set();
  const attributes = html.matchAll(/(?:\s(?:x-[\w:.-]+|@[\w:.-]+|:[\w-]+))="([^"]*)"/g);
  for (const [, expression] of attributes) {
    // Text in quotes is not code.
    const code = expression.replace(/'(?:\\.|[^'\\])*'/g, "''").replace(/`[^`]*`/g, "``");
    for (const [, name] of code.matchAll(/(?<![\w.$?])([A-Za-z_]\w*)\(/g)) {
      if (!known.has(name) && !globals.has(name) && typeof context[name] !== "function") missing.add(name);
    }
  }
  assert.deepEqual([...missing], []);
});

function loadTrends() {
  const context = vm.createContext({});
  vm.runInContext(read("trends.js") + "\nglobalThis.__trends = PalinexTrends;", context);
  return context.__trends;
}

const sampleFacts = {
  now: Date.UTC(2026, 11, 20, 12) / 1000,
  daily: [
    [Date.UTC(2026, 11, 19) / 1000 / 86400, "claude_code", "claude-opus-5-5", 100],
    [Date.UTC(2026, 11, 19) / 1000 / 86400, "claude_code", "auto", 50],
    [Date.UTC(2026, 8, 20) / 1000 / 86400, "opencode", "deepseek-v4", 30],
  ],
  hourly: [[Math.floor(Date.UTC(2026, 11, 20, 10) / 1000 / 3600), "claude_code", "claude-opus-5-5", 40]],
  requests: [
    [Date.UTC(2026, 11, 19, 10) / 1000, "claude_code", "claude-opus-5-5", 60, 4, 1],
    [Date.UTC(2026, 11, 19, 11) / 1000, "claude_code", "auto", 120, 2, 0],
  ],
  work: [[Math.floor(Date.UTC(2026, 11, 19, 10) / 1000 / 3600), 1800]],
  commits: [[Date.UTC(2026, 11, 19, 12) / 1000, "parser", "claude_code", "claude-opus-5-5"], [Date.UTC(2026, 11, 18, 12) / 1000, "other", null, null]],
  edits: [[Date.UTC(2026, 11, 19) / 1000 / 86400, "Code", "claude_code", 5]],
  models: { "claude-opus-5-5": "closed", auto: "unknown", "deepseek-v4": "open" },
  missing_folders: 2,
};

test("Trends compare windows follow the range", () => {
  const T = loadTrends();
  const range = { kind: "30d", from: "2026-11-21", to: "2026-12-20" };
  const p = T.periods(sampleFacts, range, "6m");
  assert.equal(Math.round((p.now.t1 - p.now.t0) / 86400), 30);
  assert.equal(p.length, 30);
  assert.equal(Math.round((p.then.t1 - p.then.t0) / 86400), 30);
  assert.equal(p.then.t1, p.now.t1 - 182 * 86400);
  const prev = T.periods(sampleFacts, range, "prev");
  assert.equal(prev.then.t1, p.now.t0);
  const month = T.periods(sampleFacts, range, "2026-06");
  assert.equal(month.then.t0, Date.UTC(2026, 5, 1) / 1000);
  assert.equal(month.then.t1, Date.UTC(2026, 6, 1) / 1000);
  const day = T.periods(sampleFacts, range, "2026-05-11");
  assert.equal(day.then.t1, Date.UTC(2026, 4, 12) / 1000);
  assert.equal(Math.round((day.then.t1 - day.then.t0) / 86400), 30);

  // Long ranges compare the last 30 days with 30 days at the chosen time.
  const year = { kind: "365d", from: "2025-12-21", to: "2026-12-20" };
  const y = T.periods(sampleFacts, year, "6m");
  assert.equal(Math.round((y.current.t1 - y.current.t0) / 86400), 30);
  assert.equal(y.now.t1 - y.now.t0, 365 * 86400);

  // 24 hours compares by hour, and a preset still meets a 30-day window.
  const h = T.periods(sampleFacts, { kind: "24h", from: "2026-12-19", to: "2026-12-20" }, "6m");
  assert.equal(h.now.hourly, true);
  assert.equal(h.now.t1 - h.now.t0, 86400);
  assert.equal(Math.round((h.then.t1 - h.then.t0) / 86400), 30);
  const hp = T.periods(sampleFacts, { kind: "24h" }, "prev");
  assert.equal(hp.then.t1, hp.now.t0);
  assert.equal(hp.then.hourly, true);
});

test("Trends time steps are hours, days, weeks or months", () => {
  const T = loadTrends();
  const steps = (kind, from, to) => T.steps(T.periods(sampleFacts, { kind, from, to }, "off").now);
  assert.equal(steps("24h").length, 24);
  assert.equal(steps("30d", "2026-11-21", "2026-12-20").length, 30);
  const weeks = steps("90d", "2026-09-22", "2026-12-20");
  assert.equal(weeks.length, 13);
  assert.ok(weeks.every((s) => s.week));
  assert.equal(steps("365d", "2025-12-21", "2026-12-20").length, 13);
});

test("Trends measures tokens or requests, and credits work and commits", () => {
  const T = loadTrends();
  const p = T.periods(sampleFacts, { kind: "30d", from: "2026-11-21", to: "2026-12-20" }, "off");
  const tokens = T.measure(sampleFacts, p.now, "tokens");
  assert.equal(tokens.size, 150);
  assert.equal(tokens.agent.claude_code, 150);
  assert.equal(tokens.weights.closed, 100);
  assert.equal(tokens.weights.unknown, 50);
  assert.equal(tokens.work, 1800);
  assert.equal(tokens.commits.length, 2);
  assert.equal(tokens.projects.parser, 1);
  assert.equal(tokens.edits.length, 1);
  const requests = T.measure(sampleFacts, p.now, "requests");
  assert.equal(requests.size, 2);
  assert.equal(requests.model.auto, 1);
  assert.equal(T.change(2), "▲ 2×");
  assert.equal(T.change(1), "same");
  assert.equal(T.modelName("claude-opus-5-5"), "Claude Opus 5.5");
  assert.equal(T.modelName("auto"), "Nexus router");
});
