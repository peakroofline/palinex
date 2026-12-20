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
