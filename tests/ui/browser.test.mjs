// The dashboard in a real browser, with synthetic data.
// Run: cargo build && node --test tests/ui/browser.test.mjs
// Set CHROME_PATH if Chrome is not in a usual place.
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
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

/** An environment in which Palinex sees only the files in `home`. */
function isolated(home) {
  const env = {
    ...process.env, HOME: home, USERPROFILE: home, APPDATA: path.join(home, "Roaming"), LOCALAPPDATA: path.join(home, "Local"),
    PALINEX_DB_PATH: path.join(home, "test.db"), PALINEX_CONFIG_PATH: path.join(home, "config.toml"), PALINEX_WSL_ROOT: path.join(home, "wsl"),
    PALINEX_PRICE_UPDATE: "off",
  };
  for (const name of ["XDG_DATA_HOME", "XDG_CONFIG_HOME", "GEMINI_CLI_HOME", "ANTIGRAVITY_BRAIN_DIR", "PI_CODING_AGENT_DIR", "DSH_HOME", "DSH_SESSIONS_DIR", "HERMES_HOME", "VIBE_HOME"]) delete env[name];
  return env;
}

/** Start Palinex on a free port. */
async function start(env, args) {
  const server = spawn(exe, ["--no-open", "--port", "0", ...args], { env });
  return { server, address: await printed(server.stdout, /(http:\/\/[\d.]+:\d+)/) };
}

/** Run part of a test on its own server. */
async function onServer(env, args, body) {
  const shared = address;
  const own = await start(env, args);
  address = own.address;
  try {
    await body();
  } finally {
    address = shared;
    own.server.kill();
  }
}

before(async () => {
  assert.ok(chromePath, "Chrome not found; set CHROME_PATH");
  const env = isolated(work);
  const seeded = spawnSync(exe, ["seed-test-data"], { env, encoding: "utf8" });
  assert.equal(seeded.status, 0, seeded.stderr);
  ({ server, address } = await start(env, ["--no-scan"]));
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
  await fs.promises.rm(work, { recursive: true, force: true, maxRetries: 12, retryDelay: 1000 });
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

test("Work combines projects and sessions, with one search and old links", async () => {
  await open("#/work");
  await until(`${visible(".view-projects tbody tr")}.length === 3`);
  assert.equal(await run(`${visible(".sidebar-search-btn")}.length`), 1);
  assert.equal(await run(`${visible(".nav-item")}.some((e) => e.innerText.includes("Projects"))`), false);
  assert.equal(await run(`${visible(".nav-item")}.some((e) => e.innerText.includes("Sessions"))`), false);

  await run(`(() => {
    const input = document.querySelector(".view-projects .search-view-input");
    input.value = "nothing-has-this-name";
    input.dispatchEvent(new Event("input", { bubbles: true }));
  })()`);
  await until(`${visible(".view-projects tbody tr")}.length === 0 && ${visible(".project-search .state")}.length === 1`);
  await run(`document.querySelector(".view-projects .clear-btn").click()`);
  await until(`${visible(".view-projects tbody tr")}.length === 3 && location.hash === "#/work"`);

  // Old links still work.
  await open("#/projects");
  await until(`${visible(".view-projects tbody tr")}.length === 3`);
  await open("#/search?q=test");
  await until(`${visible(".project-search .search-result")}.length > 0`);
  await run(`document.querySelector(".project-search .search-result").click()`);
  await until(`location.hash.startsWith("#/sessions/")`);

  // One row per session, and words match in any order.
  const api = await run(`(async () => {
    const get = async (q) => (await fetch("/api/work/search?q=" + q)).json();
    const a = await get("bug%20tests");
    const b = await get("tests%20bug");
    return { a: a.sessions.map((s) => s.session_id), b: b.sessions.map((s) => s.session_id), fixes: a.fixes.length };
  })()`);
  assert.ok(api.a.length > 0);
  assert.equal(new Set(api.a).size, api.a.length);
  assert.deepEqual([...api.a].sort(), [...api.b].sort());

  // The Work search shows sessions and known fixes.
  await open("#/work?q=bug%20tests");
  await until(`${visible(".view-work-search .search-result")}.length > 0`);
  assert.equal(await run(`${visible(".view-work-search .search-result")}.every((e) => e.innerText.includes("Claude") || e.innerText.includes("Antigravity") || e.innerText.includes("Codex") || e.innerText.includes("Gemini") || e.innerText.includes("OpenCode") || e.innerText.includes("Cursor") || e.innerText.includes("DeepSeek") || e.innerText.includes("Copilot") || e.innerText.includes("Mistral"))`), true);

  // The sidebar button and Ctrl K open the same search.
  await run(`document.querySelector(".sidebar-search-btn").click()`);
  await until(`${visible(".palette")}.length === 1`);
  await run(`(() => {
    const input = document.querySelector(".palette-input");
    input.value = "bug tests";
    input.dispatchEvent(new Event("input", { bubbles: true }));
  })()`);
  await until(`${visible(".palette-result")}.length > 0`);
  await run(`document.querySelector(".palette-input").dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }))`);
  await until(`${visible(".palette")}.length === 0`);
});

test("Work shows project overview, handoff and context files beside the project list", async () => {
  await open("#/work");
  await until(`${visible(".view-projects tbody tr")}.length === 3`);
  await run(`${visible(".view-projects tbody tr")}.find((e) => e.innerText.includes("acme-api")).click()`);
  await until(`location.hash.startsWith("#/work?id=") && ${visible(".view-project-intel")}.length === 1`);
  assert.equal(await run(`${visible(".category-tab, .category-tab")}.some((b) => b.innerText.trim() === "Handoff")`), true);
  assert.equal(await run(`${visible(".category-tab")}.some((b) => b.innerText.trim() === "Context files")`), true);
  assert.equal(await run(`${visible(".view-projects tbody tr")}.length`), 3);
  await run(`[...document.querySelectorAll(".view-work-detail-head .category-tab")].find((b) => b.innerText.trim() === "Sessions").click()`);
  await until(`${visible(".view-project-sessions")}.length === 1 && ${visible(".view-project-sessions tbody tr")}.length > 0`);
  await run(`document.querySelector(".view-project-sessions tbody tr").click()`);
  await until(`location.hash.startsWith("#/sessions/") && ${visible(".session-detail-pane")}.length === 1`);
  await run(`document.querySelector(".project-back, .crumb-link").click()`);
  await until(`location.hash === "#/work" || location.hash.startsWith("#/work?")`);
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
  assert.match(await run(`${visible(".escalation-card")}[0].innerText`), /Calculated from past runs/);
});

test("Home leads to the next steps", async () => {
  await open("#/home");
  // The guide explains the handoff, so its card waits until the guide is hidden.
  await until(`${visible(".guide")}.length === 1 && ${visible(".next-card")}.length === 1`);
  await run(`document.querySelector(".guide .next-hide").click()`);
  await until(`${visible(".next-card")}.length === 2`);
  assert.equal(await run(`${visible(".race-lane")}.length`), 0);
  await until(`${visible(".nav-count")}.length === 1`);
  await click("See the fixes");
  await until(`location.hash === "#/doctor" && ${visible(".doctor-card")}.length > 0`);
  assert.equal(await run(`${visible(".doctor-card")}.some((e) => /event:|_/.test(e.innerText))`), false);
});

test("Compare models opens ready to run, with an example result", async () => {
  const home = path.join(work, "example");
  fs.mkdirSync(home, { recursive: true });
  await onServer(isolated(home), ["--no-scan"], async () => {
    await open("#/experiments?tab=runs");
    await until(`${visible(".verdict-headline")}.length === 1 && ${visible(".example-note")}.length === 1`);
    await until(`${visible(".value-chart canvas")}.length === 1`);
    assert.equal(await run(`${visible(".pick-card.active")}[0].innerText.includes("Quick Python tests")`), true);
    assert.equal(await run(`${visible(".result-table tbody tr")}.length`), 5);
    // Some attempts failed: the grid shows how many passed, not a tick.
    await run(`document.querySelector(".run-result details").open = true`);
    await until(`${visible(".matrix-cell")}.length === 30`);
    assert.equal(await run(`${visible(".matrix-cell")}.every((c) => ["0/2", "1/2", "2/2"].includes(c.innerText.trim()))`), true);
  });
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

test("a new user without agents sees what to do", async () => {
  const home = path.join(work, "new-user");
  fs.mkdirSync(home, { recursive: true });
  await onServer(isolated(home), [], async () => {
    await open("#/home");
    await until(`${visible(".home-first-run")}[0]?.innerText.includes("No agent history found yet")`);
    assert.equal(await run(`${visible(".home-first-run li.found, .usage-page, .next-card")}.length`), 0);
    // There is no agent to connect.
    await until(`${visible(".guide-steps > li")}.length === 4`);
    assert.equal(await run(`document.documentElement.scrollWidth <= innerWidth`), true);

    // Each link opens its page.
    const links = await run(`${visible(".guide a")}.map((a) => a.getAttribute("href"))`);
    assert.equal(links.length, 4);
    for (const link of links) {
      await run(`location.hash = ${JSON.stringify(link)}`);
      await until(`${visible(".view")}.length > 0 && !${visible(".view-home")}.length`);
    }

    // It stays hidden, and Settings brings it back.
    await run(`location.hash = "#/home"`);
    await until(`${visible(".guide")}.length === 1`);
    await run(`document.querySelector(".guide .next-hide").click()`);
    await send("Page.reload");
    await until(`${visible(".home-first-run")}.length === 1`);
    assert.equal(await run(`${visible(".guide")}.length`), 0);
    await run(`Alpine.$data(document.querySelector("[x-data]")).setGuide(true)`);
    await until(`${visible(".guide")}.length === 1`);
  });
});

test("a stopped WSL system is read when the user asks", async () => {
  const home = path.join(work, "wsl-user");
  const folder = path.join(home, "wsl", "Ubuntu", "home", "ann", ".claude", "projects", "-home-ann-app");
  fs.mkdirSync(folder, { recursive: true });
  fs.writeFileSync(path.join(home, "wsl", "Ubuntu.stopped"), "");
  const entry = {
    type: "assistant", sessionId: "s", cwd: "/home/ann/app", requestId: "r", timestamp: "2026-01-05T10:00:00.000Z",
    message: { id: "m", role: "assistant", model: "house-model", content: "Synthetic text", usage: { input_tokens: 100, output_tokens: 10 } },
  };
  fs.writeFileSync(path.join(folder, "s.jsonl"), JSON.stringify(entry) + "\n");
  await onServer(isolated(home), [], async () => {
    await open("#/home");
    await until(`${visible(".wsl-note")}[0]?.innerText.includes("Ubuntu (WSL) is not running")`);
    await click("Start and read");
    await until(`${visible(".usage-page")}.length === 1 && !${visible(".wsl-note")}.length`);
    // The command for that agent runs in Linux.
    const commands = await run(`${visible(".guide-command")}.map((e) => e.innerText).join()`);
    if (process.platform === "win32") assert.match(commands, /^Claude Code in Ubuntu[^]*claude mcp add palinex -- "\/mnt\//);
    await open("#/settings");
    await until(`${visible(".wsl-item")}[0]?.innerText.includes("Running")`);
  });
});

test("the first scan shows progress, then the results", async () => {
  const home = path.join(work, "first-scan");
  const folder = path.join(home, ".claude", "projects", "-work-demo");
  fs.mkdirSync(folder, { recursive: true });
  const sessions = 60;
  for (let s = 0; s < sessions; s++) {
    const entries = Array.from({ length: 40 }, (_, i) => ({
      type: i % 2 ? "assistant" : "user", sessionId: `s${s}`, cwd: "/work/demo", uuid: `${s}-${i}`, requestId: `r${s}-${i}`,
      timestamp: `2026-01-05T10:00:${String(i).padStart(2, "0")}.000Z`,
      message: { id: `m${s}-${i}`, role: i % 2 ? "assistant" : "user", model: "house-model", content: "Synthetic text", usage: { input_tokens: 100, output_tokens: 10 } },
    }));
    fs.writeFileSync(path.join(folder, `s${s}.jsonl`), entries.map((e) => JSON.stringify(e) + "\n").join(""));
  }
  // The page opens first, so the test sees the scan from its start.
  await onServer(isolated(home), ["--no-scan"], async () => {
    await open("#/home");
    await until(`${visible(".home-first-run button")}.length === 1`);
    // Record what is on the page at each change, however fast the scan is.
    await run(`(() => {
      window.seen = [];
      const look = () => {
        const app = Alpine.$data(document.querySelector("[x-data]"));
        if (!app.firstScanRunning()) return;
        window.seen.push({
          usage: ${visible(".usage-page")}.length,
          card: ${visible(".home-first-run")}[0]?.innerText || "",
          rescan: ${visible(".topbar button")}.some((b) => b.innerText.includes("Rescan")),
        });
      };
      new MutationObserver(look).observe(document.body, { subtree: true, childList: true, characterData: true, attributes: true });
    })()`);
    await click("Scan now");
    await until(`${visible(".usage-page")}.length === 1 && !${visible(".home-first-run")}.length`);
    const app = `Alpine.$data(document.querySelector("[x-data]"))`;
    assert.equal(await run(`${app}.overview.total_sessions`), sessions);
    // Only the agent that was found, with the path of the program that runs.
    const commands = await run(`${visible(".guide-command code")}.map((e) => e.innerText)`);
    assert.equal(commands.length, 1);
    assert.ok(commands[0].startsWith("claude ") && commands[0].includes(`"${path.resolve(exe)}"`), commands[0]);
    assert.equal(await run(`document.documentElement.scrollWidth <= innerWidth`), true);
    const seen = (await run("window.seen")).slice(1);
    assert.ok(seen.length > 0, "the scan ended before the page showed it");
    assert.ok(seen.every((s) => s.usage === 0), "partial usage was visible");
    assert.ok(seen.some((s) => /read so far/.test(s.card) && !s.rescan));
  });
});

test("Trends replaces the old tabs and keeps the range in the link", async () => {
  await open("#/home?range=30d");
  await until(`${visible(".usage-figure")}.length`);
  assert.equal(await run(`${visible(".comparison-panel, .analytics-toolbar select")}.length`), 0);

  // The old Agents and models link opens the new page with the same range.
  await open("#/activity?tab=attribution&range=24h");
  await until(`document.querySelector("#trends-root[data-ready]") && ${visible(".tr-lead")}.length === 1`);
  assert.equal(await run(`${visible(".analytics-toolbar .seg-btn.active")}.map((b) => b.innerText.trim()).join()`), "24H");
  assert.equal(await run(`${visible(".tr-cards .tr-top")}.length`), 3);

  // The calendar is in the top bar, not a drop-down select.
  await click("30D");
  await until(`${visible(".analytics-toolbar .seg-btn.active")}.some((b) => b.innerText.trim() === "30D")`);
  await sleep(250);
  assert.match(await run(`${visible(".tr-lead")}[0].innerText`), /Claude|Antigravity|Gemini/);
  await run(`document.querySelector(".tr-compare-btn").click()`);
  await until(`${visible(".tr-calendar")}.length === 1`);
  await click("The period before");
  await until(`${visible(".tr-calendar")}.length === 0`);
  assert.match(await run(`document.querySelector(".tr-compare-btn").innerText`), /vs the period before/);
  assert.equal(await run(`${visible(".tr-side")}.length`), 2);
  assert.equal(await run(`location.hash.includes("vs=prev")`), true);
  assert.equal(await run(`document.querySelector(".tr-work-link")?.getAttribute("href").startsWith("#/work?q=")`), true);

  // Old tabs no longer exist, and 1Y/All show the month-by-month model strip.
  assert.equal(await run(`document.body.innerText.includes("Kinds of work")`), false);
  await click("All");
  await until(`${visible(".tr-era")}.length > 0 && ${visible(".analytics-toolbar .seg-btn.active")}[0].innerText.trim() === "All"`);
  assert.match(await run(`document.querySelector(".tr-lead").innerText`), /^Since /);
});

test("Trends works on every range, counts requests and filters on a click", async () => {
  await open("#/activity?range=30d");
  await until(`document.querySelector("#trends-root[data-ready]") && ${visible(".tr-lead")}.length === 1`);
  for (const range of ["24H", "7D", "30D", "90D", "1Y", "All"]) {
    await click(range);
    await until(`${visible(".analytics-toolbar .seg-btn.active")}.some((b) => b.innerText.trim() === "${range}")`);
    await sleep(250);
    assert.equal(await run(`${visible(".tr-strip")}.length`), 5, range);
    assert.equal(await run(`${visible(".tr-lead")}.length`), 1, range);
  }
  await click("30D");
  await until(`${visible(".analytics-toolbar .seg-btn.active")}.some((b) => b.innerText.trim() === "30D")`);

  // Tokens or requests.
  await click("Requests");
  await until(`location.hash.includes("measure=requests")`);
  assert.match(await run(`${visible(".tr-cards")}[0].innerText`), /of requests/);
  await click("Tokens");

  // Clicking a top card focuses the whole page on it, and Show all clears it.
  await run(`document.querySelector(".tr-top[data-show]").click()`);
  await until(`${visible(".tr-focus")}.length === 1 && location.hash.includes("show=")`);
  assert.equal(await run(`${visible(".tr-strip")}.length`), 4);
  await click("Show all");
  await until(`${visible(".tr-focus")}.length === 0 && !location.hash.includes("show=")`);
});

test("Trends shows thin history honestly, and commits", async () => {
  await open("#/activity?range=30d&vs=6m");
  await until(`document.querySelector("#trends-root[data-ready]") && ${visible(".tr-lead")}.length === 1`);
  assert.match(await run(`${visible(".tr-empty")}.map((e) => e.innerText).join(" ")`), /Almost nothing was recorded then/);

  // There are synthetic commits in the last 30 days.
  await open("#/activity?range=30d&vs=off");
  await until(`document.querySelector("#trends-root[data-ready]") && ${visible(".tr-lead")}.length === 1`);
  const text = await run(`document.querySelector("#trends-root").innerText`);
  assert.match(text, /commits are linked to an agent/);
  assert.match(text, /acme-api|py-billing|web-console/);
});

test("a session reads as messages and tool calls, and its log cannot run code", async () => {
  const home = path.join(work, "home");
  const folder = path.join(home, ".claude", "projects", "-work-demo");
  const attack = "<img src=x onerror=window.hacked=1><script>window.hacked=1</script>";
  const entry = (agent, second, type, content) => ({
    type, sessionId: "s1", cwd: "/work/demo", gitBranch: "topic", agentId: agent, isSidechain: agent !== "s1",
    uuid: agent + second, requestId: "r" + agent + second, timestamp: `2026-01-05T10:00:0${second}.000Z`,
    message: { id: "m" + agent + second, role: type, model: "house-model", content, usage: { input_tokens: 100, output_tokens: 10 } },
  });
  const write = (file, entries) => {
    fs.mkdirSync(path.dirname(path.join(folder, file)), { recursive: true });
    fs.writeFileSync(path.join(folder, file), entries.map((e) => JSON.stringify(e) + "\n").join(""));
  };
  write("s1.jsonl", [
    entry("s1", 1, "user", "Fix the parser " + attack),
    entry("s1", 2, "assistant", [
      { type: "text", text: "**Two** steps:\n\n- " + attack + "\n- [link](javascript:window.hacked=1)" },
      { type: "tool_use", id: "t1", name: "Edit", input: { file_path: "/work/demo/a.rs", old_string: "old " + attack, new_string: "new" } },
      { type: "tool_use", id: "t2", name: "Agent", input: { description: "Look " + attack, prompt: "Look" } },
    ]),
    entry("s1", 5, "user", [{ type: "tool_result", tool_use_id: "t1", content: attack + "x".repeat(60_000) + "THE END" }]),
    entry("s1", 6, "user", [{ type: "tool_result", tool_use_id: "t2", content: "Found" }]),
  ]);
  write("s1/subagents/agent-a1.jsonl", [entry("a1", 3, "user", "Look at " + attack), entry("a1", 4, "assistant", [{ type: "text", text: "Found" }])]);

  const env = isolated(home);
  assert.equal(spawnSync(exe, ["scan"], { env }).status, 0);
  const own = spawn(exe, ["--no-open", "--no-scan", "--port", "0"], { env });
  try {
    const at = await printed(own.stdout, /(http:\/\/[\d.]+:\d+)/);
    await send("Page.navigate", { url: at + "/#/sessions/claude:s1" });
    await until(`${visible(".session-row")}.length === 1`);
    await click("1 subagent");
    await until(`${visible(".session-child .session-row")}.length === 1`);

    await until(`${visible(".event-stream .call")}.length === 2`);
    assert.match(await run(`document.querySelector(".detail-header").innerText`), /no price[\s\S]*topic/);
    assert.equal(await run(`${visible(".md strong")}[0].innerText`), "Two");
    assert.equal(await run(`${visible(".call-together")}.length`), 1);
    await run(`${visible(".call .tool-toggle")}[0].click()`);
    await until(`${visible(".diff-del")}.length === 1 && ${visible(".diff-add")}.length === 1`);
    await run(`${visible(".call-body .link-btn")}.find((b) => b.innerText.startsWith("Show all")).click()`);
    await until(`${visible(".call-body")}[0].innerText.includes("THE END")`);
    await run(`${visible(".call-child")}[0].click()`);
    await until(`${visible(".detail-header")}[0].innerText.includes("Subagent of")`);
    await sleep(300);
    assert.equal(await run("window.hacked"), undefined);
    assert.equal(await run(`document.querySelectorAll(".event-stream img, .event-stream script, .event-stream a[href^=javascript]").length`), 0);
  } finally {
    own.kill();
  }
});

test("every page opens without an error", async () => {
  for (const page of ["home", "projects", "sessions", "activity", "insights", "experiments", "doctor", "settings"]) {
    await open(`#/${page}`);
    await until(`${visible(".nav-item.active")}.length === 1 && ${visible(".view")}.length > 0`);
    await sleep(700);
  }
  assert.deepEqual(errors, []);
});
