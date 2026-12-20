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
  const published = JSON.parse(fs.readFileSync(new URL("../../examples/hard-python/results.json", import.meta.url), "utf8"));
  const example = JSON.parse(read("example-run.json"));
  assert.equal(example.results.length, published.results.length);
  for (const m of ui.arenaModelSummary(example)) {
    const rows = published.results.filter((r) => r.model === m.model);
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
