// The dashboard in a real browser, with the demo data.
// Run: cargo build && node --test tests/ui/browser.test.mjs
// Set CHROME_PATH if Chrome is not in a usual place.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { after, before, test } from "node:test";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../..", import.meta.url));
const exe = process.env.PALINEX_BIN || path.join(root, "target", "debug", process.platform === "win32" ? "palinex.exe" : "palinex");
const chromePath = [
  process.env.CHROME_PATH,
  "/usr/bin/google-chrome",
  "/usr/bin/chromium",
  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
  "C:/Program Files/Google/Chrome/Application/chrome.exe",
].find((p) => p && fs.existsSync(p));

const work = fs.mkdtempSync(path.join(os.tmpdir(), "palinex-ui-"));
const errors = [];
let server, chrome, socket, address;

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

/** Resolve with the first match of `pattern` in what a process prints. */
function printed(stream, pattern) {
  return new Promise((resolve, reject) => {
    let text = "";
    const timer = setTimeout(() => reject(new Error(`no ${pattern} in: ${text}`)), 60_000);
    stream.on("data", (chunk) => {
      text += chunk;
      const match = pattern.exec(text);
      if (match) {
        clearTimeout(timer);
        resolve(match[1]);
      }
    });
  });
}

let lastId = 0;
const waiting = new Map();
function send(method, params = {}) {
  return new Promise((resolve) => {
    waiting.set(++lastId, resolve);
    socket.send(JSON.stringify({ id: lastId, method, params }));
  });
}

async function run(expression) {
  const reply = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
  assert.ok(!reply.result.exceptionDetails, JSON.stringify(reply.result.exceptionDetails));
  return reply.result.result.value;
}

/** Wait until an expression is true in the page. */
async function until(expression) {
  for (let i = 0; i < 150; i++) {
    if (await run(`Boolean(${expression})`).catch(() => false)) return;
    await sleep(100);
  }
  assert.fail(`never true: ${expression}`);
}

const visible = (selector) => `[...document.querySelectorAll(${JSON.stringify(selector)})].filter((e) => e.offsetParent)`;
const click = (text) =>
  run(`(() => {
    const button = ${visible("button, a.nav-item, a.btn")}.find((b) => b.innerText.trim() === ${JSON.stringify(text)});
    if (!button) throw new Error("no button ${text}");
    button.click();
  })()`);

async function open(hash) {
  await send("Page.navigate", { url: "about:blank" });
  await send("Page.navigate", { url: address + "/" + hash });
}

before(async () => {
  assert.ok(chromePath, "Chrome not found; set CHROME_PATH");
  server = spawn(exe, ["--demo", "--no-open", "--port", "0"], {
    env: { ...process.env, PALINEX_DB_PATH: path.join(work, "demo.db") },
  });
  address = await printed(server.stdout, /(http:\/\/[\d.]+:\d+)/);
  const args = ["--headless=new", "--remote-debugging-port=0", `--user-data-dir=${path.join(work, "chrome")}`, "--window-size=1440,1000"];
  if (process.env.CI) args.push("--no-sandbox");
  chrome = spawn(chromePath, [...args, "about:blank"]);
  const endpoint = await printed(chrome.stderr, /ws:\/\/([\d.]+:\d+)/);
  const pages = await (await fetch(`http://${endpoint}/json`)).json();
  socket = new WebSocket(pages.find((p) => p.type === "page").webSocketDebuggerUrl);
  await new Promise((resolve) => (socket.onopen = resolve));
  socket.onmessage = ({ data }) => {
    const message = JSON.parse(data);
    if (message.id) waiting.get(message.id)?.(message);
    if (message.method === "Runtime.exceptionThrown") {
      errors.push(message.params.exceptionDetails.exception?.description);
    }
    if (message.method === "Runtime.consoleAPICalled" && message.params.type === "error") {
      errors.push(message.params.args.map((a) => a.value || a.description).join(" "));
    }
  };
  await send("Runtime.enable");
  await send("Page.enable");
});

after(async () => {
  if (socket) await Promise.race([send("Browser.close"), sleep(3000)]);
  chrome?.kill();
  server?.kill();
  await sleep(500);
  fs.rmSync(work, { recursive: true, force: true, maxRetries: 5, retryDelay: 500 });
});

const chart = () => run(`echarts.getInstanceByDom(document.getElementById("chart-daily")).getOption().series.map((s) => s.type)`);

test("Home shows usage for every period, as bars or lines", async () => {
  await open("#/home");
  await until(`${visible(".usage-figure")}.length`);
  assert.ok(new Set(await chart()).has("bar"));
  await click("Lines");
  await until(`echarts.getInstanceByDom(document.getElementById("chart-daily")).getOption().series[0].type === "line"`);
  for (const period of ["24H", "7D", "30D", "90D", "1Y", "All"]) {
    await click(period);
    await until(`${visible(".analytics-toolbar .seg-btn.active")}.some((b) => b.innerText.trim() === "${period}")`);
  }
  await until(`${visible(".usage-provider")}.length > 1`);
  assert.equal(await run(`${visible(".date-popover, [aria-label='Time step']")}.length`), 0);
});

test("Projects has the search, and old search links lead there", async () => {
  await open("#/projects");
  await until(`${visible(".view-projects tbody tr")}.length === 3`);
  assert.equal(await run(`${visible(".nav-item")}.some((e) => e.innerText.trim() === "Search")`), false);

  await run(`(() => {
    const input = document.querySelector(".view-projects .search-view-input");
    input.value = "nothing-has-this-name";
    input.dispatchEvent(new Event("input", { bubbles: true }));
  })()`);
  await until(`${visible(".view-projects tbody tr")}.length === 0 && ${visible(".project-search .state")}.length === 1`);
  await run(`document.querySelector(".view-projects .clear-btn").click()`);
  await until(`${visible(".view-projects tbody tr")}.length === 3 && location.hash === "#/projects"`);

  await open("#/search?q=test");
  await until(`${visible(".project-search .search-result")}.length > 0`);
  await run(`document.querySelector(".project-search .search-result").click()`);
  await until(`location.hash.startsWith("#/sessions/")`);
});

test("the first handoff of a project loads with its memory", async () => {
  for (const name of ["acme-api", "py-billing", "web-console"]) {
    await open("#/projects");
    await until(`${visible(".view-projects tbody tr")}.length === 3`);
    await run(`${visible(".view-projects tbody tr")}.find((e) => e.innerText.includes("${name}")).click()`);
    await until(`${visible("button")}.some((b) => b.innerText.trim() === "Handoff")`);
    await click("Handoff");
    await until(`${visible(".view-project-handoff")}.length === 1 && document.body.innerText.includes("# Task handoff: ${name}")`);
    await sleep(500);
    assert.equal(await run(`document.body.innerText.includes("Could not load project memory")`), false);
  }
});

test("the leaderboard opens on a benchmark that it can rank", async () => {
  await open("#/experiments?tab=leaderboard");
  await until(`${visible(".leaderboard-table-wrap tbody tr")}.length > 1`);
  assert.equal(await run(`${visible(".view-leaderboard .seg-btn.active")}[0].innerText.trim()`), "Ranking");
  await until(`${visible(".daily-driver-model")}.length === 1`);
  // Savings from made-up data must say so.
  assert.match(await run(`${visible(".escalation-card")}[0].innerText`), /not live inference/);
});

test("Home leads to the next steps", async () => {
  await open("#/home");
  await until(`${visible(".next-card")}.length === 2 && ${visible(".home-lanes .race-lane")}.length === 5`);
  await run(`${visible("button")}.find((b) => b.innerText.trim() === "Skip to the result")?.click()`);
  await until(`${visible(".home-hero-title")}[0].innerText.includes("did best")`);
  await click("▶ Replay the race");
  await until(`${visible(".home-hero .race-clock")}.length === 1`);
  await click("Skip to the result");
  await until(`${visible(".nav-count")}.length === 1`);
  await click("See the fixes");
  await until(`location.hash === "#/doctor" && ${visible(".doctor-card")}.length > 0`);
  assert.equal(await run(`${visible(".doctor-card")}.some((e) => /event:|_/.test(e.innerText))`), false);
});

test("Compare models opens ready to run, with an example result", async () => {
  await open("#/experiments?tab=runs&play=1");
  // The example plays as a race first, and then shows its result.
  await until(`${visible(".race-lane")}.length === 5`);
  await click("Skip to the result");
  await until(`${visible(".verdict-headline")}.length === 1 && ${visible(".example-note")}.length === 1`);
  await until(`${visible(".value-chart canvas")}.length === 1`);
  assert.equal(await run(`${visible(".pick-card.active")}[0].innerText.includes("Quick Python tests")`), true);
  assert.equal(await run(`${visible(".result-table tbody tr")}.length`), 5);
  // Some attempts failed: the grid shows how many passed, not a tick.
  await run(`document.querySelector(".run-result details").open = true`);
  await until(`${visible(".matrix-cell")}.length === 30`);
  assert.equal(await run(`${visible(".matrix-cell")}.every((c) => ["0/3", "1/3", "2/3", "3/3"].includes(c.innerText.trim()))`), true);
  // The old links, and the page for commits, still open.
  for (const [link, view] of [["arena", ".run-page"], ["leaderboard", ".view-leaderboard"], ["environments", ".view-environments"], ["benchmarks", ".bench-layout"]]) {
    await open(`#/${link}`);
    await until(`${visible(view)}.length === 1`);
  }
  await open("#/environments");
  await until(`${visible(".view-environments tbody tr")}.length === 2`);
  await run(`document.querySelector(".view-environments tbody tr").click()`);
  await until(`${visible(".drawer-title")}.length > 0`);
});

test("the period comparison is in Trends, not on Home", async () => {
  await open("#/home?range=30d");
  await until(`${visible(".usage-figure")}.length`);
  assert.equal(await run(`${visible(".comparison-panel, .analytics-toolbar select")}.length`), 0);
  await open("#/activity?range=30d");
  await until(`${visible(".trend-compare .comparison-item")}.length >= 6`);
  await click("All");
  await until(`${visible(".trend-compare .comparison-item")}.length === 0 && ${visible(".compare-period")}.length === 3`);
  await click("7 days");
  await until(`${visible(".trend-compare .comparison-item")}.length >= 6`);
});

test("every page opens without an error", async () => {
  for (const page of ["home", "projects", "sessions", "activity", "insights", "experiments", "doctor", "settings"]) {
    await open(`#/${page}`);
    await until(`${visible(".nav-item.active")}.length === 1 && ${visible(".view")}.length > 0`);
    await sleep(700);
  }
  assert.deepEqual(errors, []);
});
