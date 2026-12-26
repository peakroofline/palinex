// Runs the original trends.js without a browser and writes what it says for
// many periods and choices, for original.rs:
//   TZ=UTC node original.js <folder with trends.js and app.js> <cases> [facts.json] > original.json
// Version 0.3.1 has these two files, in `ui/`. The facts are made up.
const fs = require("fs");
const [ui, count, given] = process.argv.slice(2);
const DAY = 86400;
let seed = 7;
const random = () => (seed = (seed * 48271) % 2147483647) / 2147483647;
const pick = (list) => list[Math.floor(random() * random() * list.length)];

function madeUp() {
  const now = Date.UTC(2026, 11, 20, 15, 20) / 1000;
  const runs = {
    claude_code: ["claude-opus-4-5", "claude-sonnet-4-5", "claude-haiku-4-5-20251001"],
    codex_cli: ["gpt-5.1-codex", "gpt-5"],
    opencode: ["deepseek-v3p1", "kimi-k2", "glm-4.6", "minimax-m2", "qwen3-coder", "claude-sonnet-4-5"],
    pi: ["auto", "devstral-2"],
    gemini_cli: ["gemini-3-pro", "default"],
    cursor: ["claude-sonnet-4-5", "unknown-model"],
  };
  const open = /deepseek|kimi|glm|minimax|qwen|stral/;
  const models = {};
  for (const m of Object.values(runs).flat()) models[m] = /auto|default|unknown/.test(m) ? "unknown" : open.test(m) ? "open" : "closed";
  const [daily, hourly, requests, work, commits, edits] = [{}, {}, [], {}, [], {}];
  const add = (map, key, v) => (map[key] = (map[key] || 0) + v);
  for (let i = 0; i < 520; i++) {
    const back = Math.floor(random() * random() * 800);
    const at = now - back * DAY - Math.floor(random() * 50000);
    const agent = pick(Object.keys(runs).slice(back > 300 ? 2 : 0));
    const model = pick(runs[agent]);
    const day = Math.floor(at / DAY);
    const tokens = Math.floor(random() ** 3 * 4e7) + 900;
    const secs = Math.floor(random() ** 4 * 9000) + 3;
    const tools = Math.floor(random() * 40);
    requests.push([at, agent, model, secs, tools, Math.floor(random() * 0.2 * tools)]);
    add(daily, JSON.stringify([day, agent, model]), tokens);
    if (back < 3) add(hourly, JSON.stringify([Math.floor(at / 3600), agent, model]), tokens);
    add(work, Math.floor(at / 3600), Math.min(3600, secs));
    if (i % 3 === 0) add(edits, JSON.stringify([day, pick(["Code", "Tests", "Interface", "Docs"]), agent]), 1 + Math.floor(random() * 9));
    if (i % 4 === 0) commits.push([at, pick(["acme-api", "py-billing", "web-console", "docs"]), ...(random() > 0.4 ? [agent, model] : [null, null])]);
  }
  // Enough requests on the last two days for the table by model.
  for (let i = 0; i < 60; i++) requests.push([now - i * 900, i % 3 ? "codex_cli" : "claude_code", i % 3 ? "gpt-5" : "claude-opus-4-5", 20 + i * 7, i % 5, i % 10 ? 0 : 1]);
  const rows = (map) => Object.entries(map).map(([k, v]) => [...JSON.parse(k), v]).sort((a, b) => a[0] - b[0]);
  return { now, daily: rows(daily), hourly: rows(hourly), requests, work: Object.entries(work).map(([h, s]) => [+h, s]), commits, edits: rows(edits), models, missing_folders: 3 };
}
const facts = given ? JSON.parse(fs.readFileSync(given)) : madeUp();

const app = fs.readFileSync(ui + "/app.js", "utf8");
const part = (name) => app.match(new RegExp(`function ${name}\\([\\s\\S]*?\\n}\\n`))[0];
class Clock extends Date { constructor(...a) { a.length ? super(...a) : super(facts.now * 1000); } }
const stored = {};
const box = () => ({ innerHTML: "", dataset: {}, style: { setProperty() {} }, closest: () => null, addEventListener() {}, querySelector: () => box(), contains: () => false });
const env = {
  location: { hash: "" }, history: { pushState() {}, replaceState() {} }, localStorage: { getItem: (k) => stored[k], setItem() {} },
  document: { addEventListener() {} }, agentColor: () => "#111", modelColor: () => "#222",
};
const run = new Function("Date", ...Object.keys(env), `${part("isoDayUTC")} const DATE_RANGE_LABELS = { today: 1, yesterday: 1, "24h": 1, "7d": 1, "30d": 1, "90d": 1, "180d": 1, "365d": 1, this_month: 1, previous_month: 1, this_year: 1, all: 1, custom: 1 };
  ${part("normalizeDateRangeKind")} ${part("resolveDateRangeDates")} ${part("modelFamily")} ${part("groupModels")}
  ${fs.readFileSync(ui + "/trends.js", "utf8")}; return { trends: PalinexTrends, resolve: resolveDateRangeDates };`)(Clock, ...Object.values(env));

const decode = (s) => s.replace(/&#(\d+);/g, (_, c) => String.fromCharCode(c)).replace(/&nbsp;/g, " ").replace(/&amp;/g, "&");
const texts = (html) => decode(html.replace(/<[a-z/][^>]*>/gi, "\u0001")).split("\u0001").map((s) => s.replace(/\s+/g, " ").trim()).filter(Boolean);
const all = (html, pattern) => [...html.matchAll(pattern)].map((m) => +(+m[1]).toFixed(2));

function outcome(input) {
  const root = box();
  const slot = box();
  env.location.hash = "#/trends?" + new URLSearchParams({ vs: input.vs, by: input.by, of: input.of, measure: input.measure, show: input.show });
  run.trends.show({ facts, range: run.resolve(input.range, ...(input.custom || [])), root, slot });
  const html = root.innerHTML;
  const tips = [...html.matchAll(/data-tip="([^"]*)"/g)].map((m) => texts(decode(m[1])).join("|"));
  const plain = html.replace(/data-tip="[^"]*"/g, "");
  const links = [...html.matchAll(/href="(#\/work[^"]*)"/g)].map((m) => decodeURIComponent(m[1]));
  return {
    input, texts: texts(plain), tips, links,
    ribbons: [...html.matchAll(/ d="([^"]*)"/g)].flatMap((m) => { const n = m[1].match(/-?[\d.]+(e-?\d+)?/g).map(Number); return [n[1], n[7], n[9], n[15]].map((v) => +v.toFixed(2)); }),
    shares: all(html, /<i style="width:([\d.e-]+)%"/g),
sparks: [...html.matchAll(/<svg class="tr-spark"[\s\S]*?<\/svg>/g)].map((m) => all(m[0], / height="([^"]*)"/g)),
    eras: all(html, /flex:(\d+) 1 0/g),
    calendar: {
      texts: texts(slot.innerHTML),
      days: [...slot.innerHTML.matchAll(/class="tr-day([^"]*)" data-day="(\d+)" data-vs="([^"]*)" (disabled)?[^>]*aria-label="([^"]*)" style="--heat:([^"]*)"/g)]
        .map((m) => [m[1].trim(), +m[2], m[3], !!m[4], m[5], +(+m[6]).toFixed(3)].join("|")),
    },
  };
}

const ranges = ["24h", "7d", "30d", "90d", "365d", "all", "custom", "this_month", "previous_month", "this_year", "180d", "today", "yesterday"];
const compare = ["prev", "3m", "6m", "1y", "off", "2026-02", "2026-09", "2025-11-18", "2026-08-31"];
const kinds = [["agent", ""], ["model", ""], ["weights", ""], ["agent", "agent:claude_code"], ["agent", "model:deepseek-v3p1"], ["model", "weights:open"], ["agent", "agent:nobody"]];
const inputs = [];
for (const range of ranges) for (const vs of compare) for (const [by, show] of kinds) for (const measure of ["tokens", "requests"]) {
  inputs.push({ range, vs, by, show, measure, of: ["all", "closed", "open"][inputs.length % 3], custom: range === "custom" ? ["2026-07-30", "2026-04-02"] : null });
}
const step = Math.max(1, Math.floor(inputs.length / +count));
const cases = inputs.filter((_, i) => i % step === 0).map(outcome);
console.log(JSON.stringify({ facts, cases }));
