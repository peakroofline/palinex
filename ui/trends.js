// The Trends page. The server sends facts once (src/trends.rs); every period,
// comparison and filter is computed here, so a click never waits.
const PalinexTrends = (() => {
  const DAY = 86400;
  const OTHER = "\u0000other";
  const UNNAMED = /unknown|^default$/;
  const WEIGHTS = {
    closed: { label: "Closed", color: "#7d8597" },
    open: { label: "Open", color: "#2bb3c0" },
    unknown: { label: "Not known", color: "#8b7f5c" },
  };
  const AGENTS = {
    claude_code: ["Claude Code", "claudecode-color"],
    antigravity: ["Antigravity", "antigravity-color"],
    opencode: ["OpenCode", "opencode"],
    codex_cli: ["Codex CLI", "codex"],
    gemini_cli: ["Gemini CLI", "geminicli-color"],
    deepseek_dsh: ["DeepSeek", "deepseek-color"],
    mistral_vibe: ["Mistral Vibe", "mistral-color"],
    cursor: ["Cursor", "cursor"],
    copilot_cli: ["Copilot CLI", "githubcopilot"],
    hermes: ["Hermes", "hermesagent"],
    pi: ["Pi", ""],
  };
  // Maker: what its models are called, its logo, and the hue of its models.
  const MAKERS = [
    [/claude/, "claude-color", "#d97757"],
    [/gemini|gemma/, "gemini-color", "#3987e5"],
    [/gpt|codex/, "openai", "#8f959e"],
    [/deepseek/, "deepseek-color", "#8a78e0"],
    [/stral/, "mistral-color", "#d55181"],
    [/^auto$/, "", "#1f9e78"],
    [/glm/, "zai", "#c08a10"],
    [/kimi/, "kimi", "#c08a10"],
    [/minimax/, "minimax-color", "#c08a10"],
    [/nemotron/, "nvidia-color", "#c08a10"],
    [/qwen/, "qwen-color", "#c08a10"],
    [/./, "", "#c08a10"],
  ];
  const PRESETS = [
    ["prev", "The period before"],
    ["3m", "3 months ago", 91],
    ["6m", "6 months ago", 182],
    ["1y", "1 year ago", 365],
    ["off", "No comparison"],
  ];
  const DEFAULTS = { vs: "6m", by: "agent", of: "all", measure: "tokens", show: "" };

  const esc = (s) => String(s).replace(/[&<>"']/g, (c) => "&#" + c.charCodeAt(0) + ";");
  const sum = (list) => list.reduce((a, b) => a + b, 0);
  const ranked = (totals, keep) =>
    Object.entries(totals)
      .filter(([key]) => !keep || keep(key))
      .sort((a, b) => b[1] - a[1]);
  const percentile = (list, p) => {
    if (!list.length) return 0;
    const sorted = [...list].sort((a, b) => a - b);
    return sorted[Math.floor(p * (sorted.length - 1))];
  };
  function total(rows, key, value) {
    const out = {};
    for (const row of rows) {
      const k = key(row);
      out[k] = (out[k] || 0) + value(row);
    }
    return out;
  }

  // ---- words ----

  const date = (day, options) =>
    new Date(day * DAY * 1000).toLocaleDateString("en-GB", { timeZone: "UTC", ...options });
  const shortDay = (day) => date(day, { day: "numeric", month: "short" });
  const fullDay = (day) => date(day, { day: "numeric", month: "short", year: "numeric" });
  const monthName = (day) => date(day, { month: "short", year: "numeric" });
  const number = (v) => (v >= 10 || v % 1 === 0 ? Math.round(v).toLocaleString("en-US") : v.toFixed(1));
  const percent = (v) => (v > 0 && v < 0.01 ? "<1%" : Math.round(v * 100) + "%");
  const tokens = (v) =>
    v >= 1e10
      ? (v / 1e9).toFixed(1) + "B"
      : v >= 1e9
        ? (v / 1e9).toFixed(2) + "B"
        : v >= 1e7
          ? Math.round(v / 1e6) + "M"
          : v >= 1e6
            ? (v / 1e6).toFixed(1) + "M"
            : v >= 1000
              ? Math.round(v / 1000) + "K"
              : String(Math.round(v));
  const duration = (s) =>
    s >= 3600 ? number(+(s / 3600).toFixed(1)) + " h" : s >= 60 ? number(+(s / 60).toFixed(1)) + " min" : Math.round(s) + " s";
  function change(ratio) {
    if (ratio >= 1.995) return "▲ " + number(+ratio.toFixed(1)) + "×";
    if (ratio >= 1.05) return "▲ " + percent(ratio - 1);
    if (ratio <= 0.95) return "▼ " + percent(1 - ratio);
    return "same";
  }

  function modelName(id) {
    if (id === "auto") return "Nexus router";
    if (id === OTHER) return "Other models";
    if (UNNAMED.test(id)) return "Not recorded";
    const words = { gpt: "GPT", glm: "GLM", deepseek: "DeepSeek", minimax: "MiniMax" };
    return id
      .replace(/(\d)-(\d)(?!\d)/g, "$1.$2")
      .split("-")
      .map((w) => words[w] || w.charAt(0).toUpperCase() + w.slice(1))
      .join(" ")
      .replace(/^GPT (?=\d)/, "GPT-");
  }
  const makerOf = (id) => MAKERS.find(([pattern]) => pattern.test(id));
  const label = (group, id) =>
    group === "agent" ? AGENTS[id]?.[0] || id : group === "model" ? modelName(id) : WEIGHTS[id].label;

  // ---- periods ----

  /** Days from `from` to `to`, both included, as seconds. */
  const span = (from, to, hourly = false) => ({ t0: from * DAY, t1: (to + 1) * DAY, hourly });
  const dayOf = (text) => Math.round(Date.parse(text + "T00:00:00Z") / 1000 / DAY);

  /** The chosen period, and the two periods to compare. Long periods compare
   *  the last 30 days, because "now" is not a year. */
  function periods(facts, range, vs) {
    const today = Math.floor(facts.now / DAY);
    const first = Math.min(today, ...facts.daily.map((u) => u[0]));
    const hourly = range.kind === "24h";
    const hour = (Math.floor(facts.now / 3600) + 1) * 3600;
    const to = range.to ? Math.min(dayOf(range.to), today) : today;
    const from = range.from ? dayOf(range.from) : first;
    const now = hourly ? { t0: hour - DAY, t1: hour, hourly } : span(from, to);
    const days = hourly ? 1 : to - from + 1;
    const long = days > 92;
    const current = long ? span(to - 29, to) : now;
    // A single day of months ago says little, so short periods meet 30 days.
    const length = days < 28 || long ? 30 : days;
    const preset = PRESETS.find(([key]) => key === vs);
    let then = null;
    let name = "";
    if (vs === "prev") {
      const step = hourly ? DAY : current.t1 - current.t0;
      then = { t0: current.t0 - step, t1: current.t0, hourly };
      name = "the period before";
    } else if (preset?.[2]) {
      then = span(to - preset[2] - length + 1, to - preset[2]);
      name = preset[1];
    } else if (/^\d{4}-\d{2}$/.test(vs)) {
      const [y, m] = vs.split("-").map(Number);
      then = { t0: Date.UTC(y, m - 1, 1) / 1000, t1: Date.UTC(y, m, 1) / 1000, hourly: false };
      name = monthName(then.t0 / DAY);
    } else if (/^\d{4}-\d{2}-\d{2}$/.test(vs)) {
      then = span(dayOf(vs) - length + 1, dayOf(vs));
      name = shortDay(then.t0 / DAY) + " to " + fullDay(dayOf(vs));
    }
    return { now, current, then, name, first, today, length };
  }

  /** Time steps for the charts: hours, days, weeks or months. */
  function steps(period) {
    const out = [];
    const days = Math.round((period.t1 - period.t0) / DAY);
    if (period.hourly) {
      for (let t = period.t0; t < period.t1; t += 3600) {
        const at = new Date(t * 1000);
        out.push({ t0: t, t1: t + 3600, name: at.toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" }) });
      }
    } else if (days <= 31) {
      for (let t = period.t0; t < period.t1; t += DAY) out.push({ t0: t, t1: t + DAY, name: shortDay(t / DAY) });
    } else if (days <= 92) {
      for (let t = period.t1 - Math.ceil(days / 7) * 7 * DAY; t < period.t1; t += 7 * DAY) {
        out.push({ t0: Math.max(t, period.t0), t1: t + 7 * DAY, name: shortDay(Math.max(t, period.t0) / DAY), week: true });
      }
    } else {
      const start = new Date(period.t0 * 1000);
      for (let m = start.getUTCMonth(); ; m++) {
        const t0 = Date.UTC(start.getUTCFullYear(), m, 1) / 1000;
        if (t0 >= period.t1) break;
        out.push({ t0, t1: Date.UTC(start.getUTCFullYear(), m + 1, 1) / 1000, name: monthName(t0 / DAY) });
      }
    }
    return out;
  }

  /** Everything the page shows about one period. */
  function measure(facts, period, unit) {
    const { t0, t1, hourly } = period;
    const inside = (size) => (row) => row[0] * size >= t0 && row[0] * size < t1;
    const requests = facts.requests.filter((r) => r[0] >= t0 && r[0] < t1);
    const used = facts[hourly ? "hourly" : "daily"].filter(inside(hourly ? 3600 : DAY));
    const rows =
      unit === "requests"
        ? requests.map((r) => [r[0], r[1], r[2], 1])
        : used.map((u) => [u[0] * (hourly ? 3600 : DAY), u[1], u[2], u[3]]);
    const commits = facts.commits.filter((c) => c[0] >= t0 && c[0] < t1);
    // Edits are stored per day.
    const edits = facts.edits.filter((e) => e[0] >= Math.floor(t0 / DAY) && e[0] * DAY < t1);
    return {
      ...period,
      days: Math.max(1, Math.round((t1 - t0) / DAY)),
      rows,
      requests,
      commits,
      edits,
      size: sum(rows.map((u) => u[3])),
      tokens: sum(used.map((u) => u[3])),
      work: sum(facts.work.filter(inside(3600)).map((w) => w[1])),
      agent: total(rows, (u) => u[1], (u) => u[3]),
      model: total(rows, (u) => u[2], (u) => u[3]),
      weights: total(rows, (u) => facts.models[u[2]] || "unknown", (u) => u[3]),
      projects: total(commits, (c) => c[1], () => 1),
    };
  }

  // ---- the page ----

  let facts = null;
  let range = null;
  let root = null;
  let slot = null;
  let state = { ...DEFAULTS };
  let modelShade = {};
  let calendarMonth = null;

  const groupKey = (row, group) =>
    group === "agent" ? row[1] : group === "model" ? row[2] : facts.models[row[2]] || "unknown";
  const focus = () => {
    const at = state.show.indexOf(":");
    return at < 0 ? null : { group: state.show.slice(0, at), id: state.show.slice(at + 1) };
  };
  // Requests and commits know their agent and model.
  const requestIn = (r, f) => !f || (f.group === "agent" ? r[1] : f.group === "model" ? r[2] : facts.models[r[2]] || "unknown") === f.id;
  const commitIn = (c, f) => !f || (f.group === "agent" ? c[2] : f.group === "model" ? c[3] : c[3] && (facts.models[c[3]] || "unknown")) === f.id;

  function color(group, id) {
    if (id === OTHER) return "var(--tr-rest)";
    if (group === "agent") return agentColor(id);
    if (group === "weights") return WEIGHTS[id].color;
    const hue = makerOf(id)[2];
    // Models of one maker share a hue, in a fixed order of shades.
    return [
      hue,
      `color-mix(in srgb, ${hue} 55%, var(--text))`,
      `color-mix(in srgb, ${hue} 55%, var(--background))`,
      `color-mix(in srgb, ${hue} 28%, var(--text))`,
    ][(modelShade[id] || 0) % 4];
  }

  function logo(group, id) {
    if (group === "weights") return `<i class="tr-dot" style="--c:${color(group, id)}"></i>`;
    const file = group === "agent" ? AGENTS[id]?.[1] : makerOf(id)[1];
    if (!file) return `<span class="tr-logo tr-letter" aria-hidden="true">${esc(label(group, id).charAt(0))}</span>`;
    const url = `/vendor/logos/${file}.svg`;
    return file.endsWith("-color")
      ? `<span class="tr-logo" aria-hidden="true"><img src="${url}" alt=""></span>`
      : `<span class="tr-logo tr-mono" aria-hidden="true" style="--logo:url('${url}')"></span>`;
  }

  /** A name, underlined in its color. */
  const named = (group, id) => `<span class="tr-name" style="--c:${color(group, id)}">${esc(label(group, id))}</span>`;
  const tip = (title, lines = []) =>
    esc(`<b>${esc(title)}</b>` + lines.map(([a, b]) => `<div><span>${esc(a)}</span><span>${esc(b)}</span></div>`).join(""));
  const pick = (group, id) => `data-show="${esc(group + ":" + id)}"`;
  const amount = (v) => (state.measure === "requests" ? number(v) : tokens(v));
  const unit = () => (state.measure === "requests" ? "requests" : "tokens");

  function segmented(name, options, title) {
    return `<div class="segmented" role="group" aria-label="${title}">${options
      .map(([key, text]) => {
        const on = state[name] === key;
        return `<button class="seg-btn${on ? " active" : ""}" type="button" aria-pressed="${on}" data-set="${name}" data-value="${key}">${text}</button>`;
      })
      .join("")}</div>`;
  }
  const heading = (title, right = "") => `<div class="tr-head"><h2>${title}</h2>${right}</div>`;
  const note = (text) => `<span class="tr-note">${text}</span>`;
  const empty = (text) => `<div class="tr-empty">${text}</div>`;

  function header(now, current, then, name) {
    const models = (weight) => ranked(now.model, (m) => facts.models[m] === weight && !UNNAMED.test(m))[0];
    const agentsOf = (model) =>
      ranked(total(now.rows.filter((u) => u[2] === model), (u) => u[1], (u) => u[3])).map(([agent]) => agent);
    const main = ranked(now.model, (m) => !UNNAMED.test(m))[0];
    const pace = then && then.size ? current.size / current.days / (then.size / then.days) : 0;
    const compared = !pace
      ? ""
      : pace >= 1.05
        ? ` That is ${number(+pace.toFixed(1))} times as many ${unit()} a day as ${esc(name)}.`
        : pace <= 0.95
          ? ` That is ${percent(1 - pace)} fewer ${unit()} a day than ${esc(name)}.`
          : "";
    let lead = "Nothing was recorded in this period.";
    if (main && range.kind === "all") {
      lead =
        `Since ${monthName(now.t0 / DAY)}: ${tokens(now.tokens)} tokens, ${number(now.work / 3600)} hours with agents and ${number(now.commits.length)} commits.` +
        (compared && ` You now use ${pace >= 1 ? number(+pace.toFixed(1)) + " times as many" : percent(1 - pace) + " fewer"} ${unit()} a day ${pace >= 1 ? "as" : "than"} ${esc(name)}.`);
    } else if (main) {
      lead = `You mostly use ${named("model", main[0])} in ${named("agent", agentsOf(main[0])[0])}.${compared}`;
    }

    const year = { t0: now.t1 - 360 * DAY, t1: now.t1, hourly: false };
    const history = now.hourly ? now : measure(facts, year, state.measure);
    const bars = (group, id) => {
      const own = history.rows.filter((u) => groupKey(u, group) === id);
      const values = steps(history).map((s) => sum(own.filter((u) => u[0] >= s.t0 && u[0] < s.t1).map((u) => u[3])));
      const top = Math.max(...values, 1);
      const w = 300 / values.length;
      return `<svg class="tr-spark" viewBox="0 0 300 34" preserveAspectRatio="none" aria-hidden="true">${values
        .map((v, i) => {
          const h = Math.max(1, (v / top) * 32);
          return `<rect x="${i * w + 1}" y="${34 - h}" width="${w - 2}" height="${h}" style="fill:${v ? color(group, id) : "var(--tr-rest)"}"/>`;
        })
        .join("")}</svg>`;
    };
    const card = (title, group, entry) => {
      if (!entry) return `<div class="tr-card tr-top"><span class="tr-kicker">${title}</span><span class="tr-note">None in this period.</span></div>`;
      const [id, size] = entry;
      const before = then ? (then[group][id] || 0) / (then.size || 1) : 0;
      const count = new Set(now.rows.filter((u) => u[1] === id).map((u) => u[2])).size;
      const facts_ = [
        `${percent(size / now.size)} of ${unit()}`,
        group === "agent" ? `${count} ${count === 1 ? "model" : "models"}` : "in " + agentsOf(id).slice(0, 2).map((a) => label("agent", a)).join(" and "),
      ];
      if (then) facts_.push(before ? `was ${percent(before)}` : "new since then");
      const on = state.show === group + ":" + id;
      return `<button class="tr-card tr-top" type="button" ${pick(group, id)} aria-pressed="${on}" style="--c:${color(group, id)}">
        <span class="tr-kicker">${title}</span>${logo(group, id)}<b>${named(group, id)}</b>
        <span class="tr-note">${esc(facts_.join(" · "))}</span>${bars(group, id)}
        <span class="tr-kicker">${now.hourly ? "by hour" : "last 12 months"}</span></button>`;
    };
    return `<p class="tr-lead">${lead}</p><div class="tr-cards">${card("Top agent", "agent", ranked(now.agent)[0])}${card("Top closed model", "model", models("closed"))}${card("Top open model", "model", models("open"))}</div>`;
  }

  function workUrl(period, { agent, model } = {}) {
    const params = new URLSearchParams();
    if (agent) params.set("agent", agent);
    if (model) params.set("model", model);
    if (period && !period.hourly) {
      params.set("from", new Date(period.t0 * 1000).toISOString().slice(0, 10));
      params.set("to", new Date((period.t1 - DAY) * 1000).toISOString().slice(0, 10));
    }
    return "#/work" + (params.toString() ? "?" + params.toString() : "");
  }

  function focusBar(now) {
    const f = focus();
    if (!f) return "";
    const requests = now.requests.filter((r) => requestIn(r, f));
    const days = facts.daily.filter((u) => groupKey(u, f.group) === f.id).map((u) => u[0]);
    const parts = [
      `${amount(now[f.group][f.id] || 0)} ${unit()}`,
      state.measure === "requests" ? "" : `${number(requests.length)} requests`,
      `${number(now.commits.filter((c) => commitIn(c, f)).length)} commits linked`,
      requests.length ? `typical run ${duration(percentile(requests.map((r) => r[3]), 0.5))}` : "",
    ];
    const used = days.length ? `first used ${fullDay(Math.min(...days))}, last used ${fullDay(Math.max(...days))}` : "";
    const work = workUrl(now, f.group === "agent" ? { agent: f.id } : f.group === "model" ? { model: f.id } : {});
    return `<div class="tr-focus" style="--c:${color(f.group, f.id)}">${logo(f.group, f.id)}<b>${named(f.group, f.id)}</b>${parts
      .filter(Boolean)
      .map((p) => `<span>${p}</span>`)
      .join("")}${note(used)}<a class="btn btn-secondary btn-sm" href="${work}">Open in Work</a><button class="btn btn-secondary btn-sm" type="button" data-set="show" data-value="">Show all</button></div>`;
  }

  /** The main model of each month, and the two behind it. */
  function eras(now) {
    if (now.days <= 92) return "";
    const months = steps(now).map((s) => {
      const size = total(
        now.rows.filter((u) => u[0] >= s.t0 && u[0] < s.t1 && !UNNAMED.test(u[2])),
        (u) => u[2],
        (u) => u[3]
      );
      const all = sum(Object.values(size));
      const enough = state.measure === "requests" ? all >= 5 : all >= 1e6;
      return { ...s, top: enough ? ranked(size).map(([id, v]) => [id, v / all]).filter(([, v]) => v >= 0.03).slice(0, 3) : [] };
    });
    const runs = [];
    for (const m of months) {
      const id = m.top[0]?.[0] || "";
      const last = runs.at(-1);
      if (last && last.id === id) last.months.push(m);
      else runs.push({ id, months: [m] });
    }
    const bar = runs
      .map(({ id, months: list }) => {
        if (!id) return `<span class="tr-era tr-era-none" style="flex:${list.length} 1 0"></span>`;
        const when = list[0].name + (list.length > 1 ? " to " + list.at(-1).name : "");
        const short = modelName(id).replace(/^(Claude|Gemini|DeepSeek) /, "");
        return `<button class="tr-era" type="button" ${pick("model", id)} style="flex:${list.length} 1 0;--c:${color("model", id)}" data-tip="${tip(modelName(id), [[when, ""]])}">${logo("model", id)}<span>${esc(short)}</span></button>`;
      })
      .join("");
    const behind = months
      .map((m) => {
        const others = m.top.slice(1);
        const lines = m.top.map(([id, v]) => [modelName(id), percent(v)]);
        return `<span class="tr-behind" ${m.top.length ? `data-tip="${tip(m.name, lines)}"` : ""}>${others.map(([id]) => logo("model", id)).join("")}</span>`;
      })
      .join("");
    return (
      heading("Your main model, month by month", note(`by ${unit()}, with the next two below`)) +
      `<div class="tr-scroll"><div class="tr-eras"><div class="tr-era-row">${bar}</div><div class="tr-era-row">${behind}</div>
       <div class="tr-ends"><span>${months[0].name}</span><span>${months.at(-1).name}</span></div></div></div>`
    );
  }

  const WIDTH = 900;
  const LEFT = 44;

  function usage(now, current, then, name) {
    const f = focus();
    const group = f ? f.group : state.by;
    const at = steps(now);
    const keep = f ? [f.id] : ranked(now[group]).map(([id]) => id).slice(0, group === "model" ? 8 : 7);
    const within = (t, s) => t >= s.t0 && t < s.t1;
    const stacks = at.map((s) =>
      total(now.rows.filter((u) => within(u[0], s)), (u) => (keep.includes(groupKey(u, group)) ? groupKey(u, group) : OTHER), (u) => u[3])
    );
    const work = at.map((s) => sum(facts.work.filter((w) => within(w[0] * 3600, s) && within(w[0] * 3600, now)).map((w) => w[1])));
    const commits = now.commits.filter((c) => commitIn(c, f));
    const commitsAt = at.map((s) => commits.filter((c) => within(c[0], s)).length);
    const requests = now.requests.filter((r) => requestIn(r, f));
    const longAt = at.map((s) => {
      const list = requests.filter((r) => within(r[0], s)).map((r) => r[3]);
      return list.length >= 10 ? percentile(list, 0.9) : 0;
    });

    const bars = (values, height, format, stacked) => {
      const totals = stacked ? values.map((v) => sum(Object.values(v))) : values;
      const top = Math.max(...totals, 1e-9);
      const w = (WIDTH - LEFT) / at.length;
      const bar = Math.min(w - Math.min(6, w * 0.3), 46);
      let out = `<line class="tr-grid" x1="${LEFT}" x2="${WIDTH}" y1="6" y2="6"/><line class="tr-axis" x1="${LEFT}" x2="${WIDTH}" y1="${height}" y2="${height}"/>
        <text x="${LEFT - 6}" y="10" text-anchor="end">${totals.some(Boolean) ? format(top) : ""}</text><text x="${LEFT - 6}" y="${height}" text-anchor="end">0</text>`;
      at.forEach((s, i) => {
        const x = LEFT + i * w + (w - bar) / 2;
        let y = height;
        const lines = [];
        for (const id of stacked ? [...keep, OTHER].filter((k) => values[i][k]) : [""]) {
          const v = stacked ? values[i][id] : values[i];
          const h = (v / top) * (height - 6);
          const gap = h > 3 ? 1 : 0;
          y -= h;
          if (h > 0.2) {
            out += `<rect x="${x}" y="${y + gap}" width="${bar}" height="${Math.max(0.6, h - gap)}" rx="1.5" style="fill:${stacked ? color(group, id) : "var(--tr-bar)"}"/>`;
          }
          lines.push([stacked ? (id === OTHER ? "Everything else" : label(group, id)) : "", format(v)]);
        }
        out += `<rect x="${LEFT + i * w}" y="0" width="${w}" height="${height}" fill="transparent" data-tip="${tip((s.week ? "Week of " : "") + s.name, lines)}"/>`;
      });
      return out;
    };
    const against = (value) => {
      if (!then || f || !value(then)) return "";
      return esc(change(value(current) / current.days / (value(then) / then.days)) + " a day vs " + name);
    };
    const strip = (title, value, sub, chart, height) =>
      `<div class="tr-strip"><div><span class="tr-note">${title}</span><b>${value}</b><span class="tr-note">${sub}</span></div>
       <svg viewBox="0 0 ${WIDTH} ${height + 2}" role="img" aria-label="${title}">${chart}</svg></div>`;
    const every = Math.ceil(at.length / 10);
    const axis = at
      .map((s, i) =>
        i % every ? "" : `<text x="${LEFT + ((i + 0.5) * (WIDTH - LEFT)) / at.length}" y="12" text-anchor="middle">${esc(s.name.replace(/ 20(\d\d)$/, " ’$1"))}</text>`
      )
      .join("");
    const legend = keep
      .map((id) => `<button type="button" ${pick(group, id)}><i class="tr-dot" style="--c:${color(group, id)}"></i>${group === "weights" ? "" : logo(group, id)}${esc(label(group, id))}</button>`)
      .join("");
    const rest = stacks.some((s) => s[OTHER]) ? `<span><i class="tr-dot" style="--c:var(--tr-rest)"></i>Everything else</span>` : "";
    const table = `<details class="advanced"><summary>See the numbers</summary><div class="tr-scroll"><table class="data-table compact"><thead><tr><th scope="col">When</th><th scope="col" class="num">${unit() === "tokens" ? "Tokens" : "Requests"}</th><th scope="col" class="num">Time with an agent</th><th scope="col" class="num">Commits</th></tr></thead><tbody>${at
      .map((s, i) => `<tr><td>${esc(s.name)}</td><td class="num">${amount(sum(Object.values(stacks[i])))}</td><td class="num">${duration(work[i])}</td><td class="num">${number(commitsAt[i])}</td></tr>`)
      .join("")}</tbody></table></div></details>`;
    return (
      heading("How your usage moved", segmented("by", [["agent", "Agents"], ["model", "Models"], ["weights", "Open or closed"]], "Color by")) +
      strip(unit() === "tokens" ? "Tokens" : "Requests", amount(f ? now[f.group][f.id] || 0 : now.size), against((p) => p.size), bars(stacks, 150, amount, true), 150) +
      (f ? "" : strip("Time with an agent at work", number(+(now.work / 3600).toFixed(1)) + " h", against((p) => p.work), bars(work, 54, (v) => duration(v).replace(" min", "m").replace(" ", "")), 54)) +
      strip(f ? "Commits linked" : "Commits", number(commits.length), against((p) => p.commits.length), bars(commitsAt, 54, number), 54) +
      strip("Long runs", duration(percentile(requests.map((r) => r[3]), 0.9)), "1 in 10 requests takes longer", bars(longAt, 54, (v) => duration(v).replace(" min", "m").replace(" ", "")), 54) +
      `<div class="tr-strip tr-strip-axis"><span></span><svg viewBox="0 0 ${WIDTH} 16" aria-hidden="true">${axis}</svg></div><div class="tr-legend">${legend}${rest}</div>${table}`
    );
  }

  function thenAndNow(current, then, name, thin) {
    if (!then) return "";
    const title = name.charAt(0).toUpperCase() + name.slice(1);
    if (thin) {
      return heading("Then and now") + empty(`Almost nothing was recorded then (${esc(name)}). Pick another time in the calendar at the top.`);
    }
    const perDay = current.days !== then.days;
    const a = perDay ? current.days : 1;
    const b = perDay ? then.days : 1;
    const when = (p) => (p.hourly ? "24 hours" : `${fullDay(p.t0 / DAY)} to ${fullDay(p.t1 / DAY - 1)}`);
    const known = (id) => !UNNAMED.test(id);
    const side = (p, text) => {
      const who = (group, keep) =>
        ranked(p[group], keep)
          .slice(0, 3)
          .map(([id, v]) => `<div class="tr-who">${logo(group, id)}<span>${named(group, id)} ${note(percent(v / p.size))}</span></div>`)
          .join("");
      const mix = ranked(p.agent)
        .filter(([, v]) => v / p.size > 0.003)
        .map(([id, v]) => `<i style="flex:${v};--c:${color("agent", id)}" data-tip="${tip(label("agent", id), [[percent(v / p.size), ""]])}"></i>`)
        .join("");
      const shipped = ranked(p.projects).slice(0, 3).map(([id, n]) => `<b>${esc(id)}</b> ${note(n)}`);
      return `<div class="tr-card tr-side"><h3>${esc(text)}</h3>${note(when(p))}<div class="tr-mix">${mix}</div>${who("agent")}
        <p class="tr-note">Main models · ${percent((p.weights.open || 0) / p.size)} of ${unit()} on open models</p>${who("model", known)}
        <p class="tr-note">Shipping, by commits</p><div>${shipped.join(" · ") || note("No commits found")}</div></div>`;
    };
    const row = (text, value, format, whole) => {
      const now_ = value(current) / (whole ? 1 : a);
      const then_ = value(then) / (whole ? 1 : b);
      const top = Math.max(now_, then_) || 1;
      return `<tr><th scope="row">${text}</th><td>${format(then_)}</td><td>${format(now_)}</td><td class="tr-pair"><i style="width:${(then_ / top) * 100}%"></i><i style="width:${(now_ / top) * 100}%"></i></td><td>${then_ ? change(now_ / then_) : now_ ? "new" : "same"}</td></tr>`;
    };
    const day = perDay ? " a day" : "";
    const secs = (p) => p.requests.map((r) => r[3]);
    const used = (p) => ranked(p.model, known).filter(([, v]) => v / p.size > 0.01).map(([id]) => id);
    const [ids, old] = [used(current), used(then)];
    const chips = (list) =>
      list.slice(0, 6).map((id) => `<button class="tr-chip" type="button" ${pick("model", id)}>${logo("model", id)}${esc(modelName(id))}</button>`).join("") || note("None");
    return `${heading("Then and now", note(perDay ? "daily averages, because the periods differ in length" : "two periods of the same length"))}
      <div class="tr-sides">${side(then, title)}${side(current, "Now")}</div>
      <table class="tr-table"><thead><tr><th></th><th scope="col">Then</th><th scope="col">Now</th><th class="tr-pair"></th><th scope="col">Change</th></tr></thead><tbody>
      ${row("Tokens" + day, (p) => p.tokens, tokens)}
      ${row("Time with an agent at work" + day, (p) => p.work, duration)}
      ${row("Requests you made" + day, (p) => p.requests.length, number)}
      ${row("Commits" + day, (p) => p.commits.length, number)}
      ${current.hourly ? "" : row("File edits by agents" + day, (p) => sum(p.edits.map((e) => e[3])), number)}
      ${perDay ? "" : row("Projects shipped to", (p) => Object.keys(p.projects).length, number, true)}
      ${row("Tool calls per request", (p) => +(sum(p.requests.map((r) => r[4])) / (p.requests.length || 1)).toFixed(1), number, true)}
      ${row("Time on one request, typical", (p) => percentile(secs(p), 0.5), duration, true)}
      ${row("Time on one request, longest 1 in 10", (p) => percentile(secs(p), 0.9), duration, true)}
      </tbody></table>
      <div class="tr-two"><div>${note("New since then")}<div class="tr-chips">${chips(ids.filter((id) => !old.includes(id)))}</div></div>
      <div>${note("You stopped using")}<div class="tr-chips">${chips(old.filter((id) => !ids.includes(id)))}</div></div></div>`;
  }

  /** Ribbons from each model to the agents that ran it. */
  function flow(now) {
    const head = heading("Which model runs in which agent", segmented("of", [["all", "All"], ["closed", "Closed"], ["open", "Open"]], "Models"));
    const rows = now.rows.filter((u) => state.of === "all" || facts.models[u[2]] === state.of);
    const all = sum(rows.map((u) => u[3]));
    if (!all) return head + empty(`No ${state.of === "all" ? "" : state.of + " "}models in this period.`);
    const size = (u) => u[3];
    const keep = ranked(total(rows, (u) => u[2], size)).slice(0, 9).map(([id]) => id);
    const model = (u) => (keep.includes(u[2]) ? u[2] : OTHER);
    const byModel = total(rows, model, size);
    const byAgent = total(rows, (u) => u[1], size);
    const links = total(rows, (u) => JSON.stringify([model(u), u[1]]), size);
    const place = (entries) => {
      const heights = entries.map(([, v]) => Math.max(3, (v / all) * 190));
      const slots = heights.map((h) => Math.max(26, h) + 8);
      const at = {};
      let y = 0;
      entries.forEach(([id], i) => {
        at[id] = { y: y + (slots[i] - heights[i]) / 2, h: heights[i], used: 0 };
        y += slots[i];
      });
      return { at, height: y };
    };
    const models = ranked(byModel);
    const agents = ranked(byAgent);
    const [left, right] = [place(models), place(agents)];
    const height = Math.max(left.height, right.height);
    const [dl, dr] = [(height - left.height) / 2, (height - right.height) / 2];
    const [x1, x2] = [230, WIDTH - 190];
    const mid = (x1 + x2) / 2;
    const f = focus();
    let out = "";
    for (const [m] of models) {
      for (const [a] of agents) {
        const v = links[JSON.stringify([m, a])];
        if (!v) continue;
        const [p, q] = [left.at[m], right.at[a]];
        const [h1, h2] = [(v / byModel[m]) * p.h, (v / byAgent[a]) * q.h];
        const [y1, y2] = [dl + p.y + p.used, dr + q.y + q.used];
        p.used += h1;
        q.used += h2;
        const dim = f && f.group !== "weights" && f.id !== m && f.id !== a;
        out += `<path class="tr-ribbon${dim ? " dim" : ""}" style="--c:${color("agent", a)}" d="M${x1 + 8},${y1}C${mid},${y1} ${mid},${y2} ${x2},${y2}L${x2},${y2 + h2}C${mid},${y2 + h2} ${mid},${y1 + h1} ${x1 + 8},${y1 + h1}Z" data-tip="${tip(`${modelName(m)} in ${label("agent", a)}`, [[`${amount(v)} ${unit()}`, percent(v / all)]])}"/>`;
      }
    }
    const node = (x, y, w, group, id, v) => {
      const share = note(percent(v / all));
      const text = id === OTHER ? "<span>Other models</span>" : named(group, id);
      const icon = id === OTHER ? "" : logo(group, id);
      const inner = `${group === "model" ? share + text + icon : icon + text + share}`;
      const body =
        id === OTHER
          ? `<div xmlns="http://www.w3.org/1999/xhtml" class="tr-node tr-node-${group}">${inner}</div>`
          : `<a xmlns="http://www.w3.org/1999/xhtml" class="tr-node tr-node-${group}" href="${workUrl(now, group === "model" ? { model: id } : { agent: id })}">${inner}</a>`;
      return `<foreignObject x="${x}" y="${y - 13}" width="${w}" height="26">${body}</foreignObject>`;
    };
    for (const [id, v] of models) {
      const p = left.at[id];
      const fill = id === OTHER ? "var(--tr-rest)" : WEIGHTS[facts.models[id] || "unknown"].color;
      out += `<rect x="${x1}" y="${dl + p.y}" width="8" height="${p.h}" rx="2" style="fill:${fill}"/>` + node(0, dl + p.y + p.h / 2, x1 - 8, "model", id, v);
    }
    for (const [id, v] of agents) {
      const p = right.at[id];
      out += `<rect x="${x2}" y="${dr + p.y}" width="8" height="${p.h}" rx="2" style="fill:${color("agent", id)}"/>` + node(x2 + 16, dr + p.y + p.h / 2, 174, "agent", id, v);
    }
    const key = Object.values(WEIGHTS).map((w) => `<span><i class="tr-dot" style="--c:${w.color}"></i>${w.label}</span>`).join("");
    return `${head}<div class="tr-scroll tr-flow"><svg viewBox="0 0 ${WIDTH} ${height + 4}" role="img" aria-label="${unit()} from each model to each agent">${out}</svg></div><div class="tr-legend">${key}</div>`;
  }

  function output(now) {
    const f = focus();
    const bars = (entries, format, work) => {
      const top = Math.max(...entries.map(([, v]) => v), 1);
      return (
        entries
          .map(([text, v]) => {
            const label = work
              ? `<a class="tr-work-link" href="#/work?q=${encodeURIComponent(text)}" title="Open in Work">${esc(text)}</a>`
              : esc(text);
            return `<div class="tr-line"><span title="${esc(text)}">${label}</span><i style="width:${(v / top) * 100}%"></i><span>${format(v)}</span></div>`;
          })
          .join("") || empty("Nothing in this period.")
      );
    };
    const commits = now.commits.filter((c) => commitIn(c, f));
    const edits = now.edits.filter((e) => !f || f.group !== "agent" || e[2] === f.id);
    const kinds = total(edits, (e) => e[1], (e) => e[3]);
    const all = sum(Object.values(kinds));
    const linked = now.commits.filter((c) => c[2]).length;
    return `<div class="tr-two"><div>${heading("What you shipped", note("commits by project"))}${bars(ranked(total(commits, (c) => c[1], () => 1)).slice(0, 7), number, true)}
      ${now.commits.length ? `<p class="tr-note">${number(linked)} of ${number(now.commits.length)} commits are linked to an agent.</p>` : ""}</div>
      <div>${heading("What agents changed", note("kind of file, by edits"))}${bars(ranked(kinds).slice(0, 7), (v) => percent(v / all))}</div></div>`;
  }

  function byModel(now) {
    const f = focus();
    const need = now.hourly ? 5 : now.days <= 7 ? 15 : 40;
    const first = {};
    for (const u of facts.daily) {
      const key = u[1] + " " + u[2];
      first[key] = Math.min(first[key] ?? Infinity, u[0]);
    }
    const groups = {};
    for (const r of now.requests) (groups[r[1] + " " + r[2]] ||= []).push(r);
    const rows = Object.entries(groups)
      .map(([key, list]) => ({ agent: list[0][1], model: list[0][2], list, since: first[key] ?? 0 }))
      .filter((g) => g.list.length >= need && !UNNAMED.test(g.model) && requestIn(g.list[0], f));
    const head = heading("How agents work for you, model by model", note("your own requests, oldest model first"));
    if (!rows.length) return head + empty(`Not enough requests in this period. It needs ${need} for a model.`);
    const agents = ranked(total(rows, (g) => g.agent, (g) => g.list.length)).map(([id]) => id);
    const longest = Math.max(60, ...rows.map((g) => percentile(g.list.map((r) => r[3]), 0.9)));
    const row = (g) => {
      const secs = g.list.map((r) => r[3]);
      const [typical, long] = [percentile(secs, 0.5), percentile(secs, 0.9)];
      const calls = sum(g.list.map((r) => r[4]));
      const at = (v) => 4 + (v / longest) * 290;
      return `<tr><th scope="row"><a href="${workUrl(now, { agent: g.agent })}" title="Open ${esc(label("agent", g.agent))} in Work">${logo("agent", g.agent)}</a><a class="tr-name" style="--c:${color("model", g.model)}" href="${workUrl(now, { agent: g.agent, model: g.model })}" title="Open in Work">${esc(modelName(g.model))}</a></th><td>${number(g.list.length)}</td>
        <td class="tr-time"><svg viewBox="0 0 300 14" preserveAspectRatio="none" aria-hidden="true"><line x1="${at(typical)}" x2="${at(long)}" y1="7" y2="7" style="stroke:${color("agent", g.agent)}"/><rect x="${at(typical) - 1}" y="1" width="2" height="12"/></svg>${note(`${duration(typical)} to ${duration(long)}`)}</td>
        <td>${number(+(calls / g.list.length).toFixed(1))}</td><td>${calls ? number(+((100 * sum(g.list.map((r) => r[5]))) / calls).toFixed(1)) : "—"}</td></tr>`;
    };
    return `${head}<div class="tr-scroll"><table class="tr-table tr-models"><thead><tr><th scope="col">Agent and model</th><th scope="col">Requests</th><th scope="col">Time on one request, typical to long</th><th scope="col">Tool calls per request</th><th scope="col">Failed calls per 100</th></tr></thead><tbody>${agents
      .map((a) => rows.filter((g) => g.agent === a).sort((x, y) => x.since - y.since).map(row).join(""))
      .join("")}</tbody></table></div>
      <p class="tr-note">Compare models inside one agent only, because agents record failures in different ways. These are your real requests, not a test: for that, use <a href="#/experiments">Compare models</a>.</p>`;
  }

  function counted() {
    const missing = facts.missing_folders
      ? `<li>${number(facts.missing_folders)} project folders are gone from this computer, so their commits cannot be read.</li>`
      : "";
    return `<details class="advanced tr-counted"><summary>How this is counted</summary><ul class="limitations-list">
      <li>Tokens include cache. Days are UTC, hours are your local time.</li>
      <li>A request is a message that you wrote. Messages that agents add themselves are left out. Its time is the work until your next message.</li>
      <li>Time with an agent counts side-by-side agents once, and a break as 2 minutes at most.</li>
      <li>Commits are yours only, by the git email of each repository. One is linked to an agent when the agent printed its hash, or ran a commit command within 2 minutes. They update with Rescan.</li>
      ${missing}<li>Open or closed comes from models.dev. Nexus is a router, and the log does not say which model answered, so it is “not known”.</li>
      <li>Some agents do not record tokens for every answer. Requests can show more use than tokens.</li></ul></details>`;
  }

  // ---- the calendar ----

  function compareLabel(p) {
    const preset = PRESETS.find(([key]) => key === state.vs);
    return preset ? preset[1] : p.name;
  }

  function calendar(p) {
    const month = calendarMonth;
    const [y, m] = month.split("-").map(Number);
    const start = Date.UTC(y, m - 1, 1) / 1000 / DAY;
    const end = Date.UTC(y, m, 1) / 1000 / DAY;
    const usage_ = total(facts.daily.filter((u) => u[0] >= start && u[0] < end), (u) => u[0], (u) => u[3]);
    const top = Math.max(...Object.values(usage_), 1);
    const blanks = (new Date(start * DAY * 1000).getUTCDay() + 6) % 7;
    const iso = (day) => new Date(day * DAY * 1000).toISOString().slice(0, 10);
    const days = Array.from({ length: end - start }, (_, i) => {
      const day = start + i;
      const inThen = p.then && day * DAY >= p.then.t0 && day * DAY < p.then.t1;
      const inNow = day * DAY >= p.current.t0 && day * DAY < p.current.t1;
      const off = day > p.today || day < p.first;
      const heat = usage_[day] ? 0.25 + 0.75 * Math.sqrt(usage_[day] / top) : 0;
      return `<button type="button" class="tr-day${inThen ? " then" : ""}${inNow ? " now" : ""}" data-day="${day}" data-vs="${iso(day)}" ${off ? "disabled" : ""} aria-pressed="${state.vs === iso(day)}" aria-label="${fullDay(day)}, ${tokens(usage_[day] || 0)} tokens" style="--heat:${heat}">${i + 1}</button>`;
    }).join("");
    const month1 = (step) => new Date(Date.UTC(y, m - 1 + step, 1)).toISOString().slice(0, 7);
    const presets = PRESETS.map(([key, text]) => `<button type="button" class="tr-preset" data-vs="${key}" aria-pressed="${state.vs === key}">${text}</button>`).join("");
    const earlier = end - 1 >= p.first && start > p.first;
    const later = end <= p.today;
    return `<div class="tr-presets">${presets}</div><div class="tr-month">
      <div class="tr-month-head"><button type="button" class="icon-btn" data-month="${month1(-1)}" aria-label="Month before" ${earlier ? "" : "disabled"}>‹</button>
      <button type="button" class="tr-month-name" data-vs="${month}" aria-pressed="${state.vs === month}" title="Compare with this whole month">${date(start, { month: "long", year: "numeric" })}</button>
      <button type="button" class="icon-btn" data-month="${month1(1)}" aria-label="Month after" ${later ? "" : "disabled"}>›</button></div>
      <div class="tr-days">${["M", "T", "W", "T", "F", "S", "S"].map((d) => `<span aria-hidden="true">${d}</span>`).join("")}${"<span></span>".repeat(blanks)}${days}</div>
      <p class="tr-note">A day picks the ${p.length} days that end on it. The name picks the whole month. Dots show how much you used.</p></div>`;
  }

  function drawCompare(p, keepOpen) {
    const when = p.then && !p.then.hourly ? `${shortDay(p.then.t0 / DAY)} to ${fullDay(p.then.t1 / DAY - 1)}` : "";
    const name = compareLabel(p);
    slot.innerHTML = `<div class="tr-compare"><button class="btn btn-secondary btn-sm tr-compare-btn" type="button" aria-haspopup="dialog" aria-expanded="${!!keepOpen}">
      <svg class="icon icon-sm" viewBox="0 0 24 24" aria-hidden="true"><rect x="3" y="4.5" width="18" height="16" rx="2.5"/><path d="M3 9.5h18M8 2.5v4M16 2.5v4"/></svg>
      <span>${state.vs === "off" ? "Compare" : "vs " + esc(name.charAt(0).toLowerCase() + name.slice(1))}</span>${PRESETS.some(([key]) => key === state.vs) && when ? note(when) : ""}</button>
      <div class="tr-calendar" role="dialog" aria-label="Compare with" ${keepOpen ? "" : "hidden"}>${calendar(p)}</div></div>`;
    const panel = slot.querySelector(".tr-calendar");
    const button = slot.querySelector(".tr-compare-btn");
    button.onclick = () => {
      panel.hidden = !panel.hidden;
      button.setAttribute("aria-expanded", String(!panel.hidden));
      if (!panel.hidden) (panel.querySelector('[aria-pressed="true"]') || panel.querySelector("button")).focus();
    };
    const preview = (day) => {
      const last = Number(day);
      panel.querySelectorAll(".tr-day").forEach((d) => {
        const at = Number(d.dataset.day);
        d.classList.toggle("preview", day !== null && at <= last && at > last - p.length);
      });
    };
    panel.onmouseover = (e) => preview(e.target.closest(".tr-day:not(:disabled)")?.dataset.day ?? null);
    panel.onmouseleave = () => preview(null);
    panel.onclick = (e) => {
      const target = e.target.closest("button");
      if (!target) return;
      if (target.dataset.month) {
        const step = target.getAttribute("aria-label");
        calendarMonth = target.dataset.month;
        drawCompare(p, true);
        const again = slot.querySelector(`[aria-label="${step}"]`);
        (again.disabled ? slot.querySelector(".tr-month-name") : again).focus();
      } else if (target.dataset.vs) {
        state.vs = target.dataset.vs;
        try {
          localStorage.setItem("palinex-trends-vs", state.vs);
        } catch {}
        save(false);
        draw();
        slot.querySelector(".tr-compare-btn").focus();
      }
    };
    panel.onkeydown = (e) => {
      const move = { ArrowLeft: -1, ArrowRight: 1, ArrowUp: -7, ArrowDown: 7 }[e.key];
      const day = document.activeElement?.dataset?.day;
      if (!move || !day) return;
      e.preventDefault();
      panel.querySelector(`.tr-day[data-day="${Number(day) + move}"]:not(:disabled)`)?.focus();
    };
  }

  function closeCalendar() {
    const panel = slot?.querySelector(".tr-calendar");
    if (!panel || panel.hidden) return false;
    panel.hidden = true;
    slot.querySelector(".tr-compare-btn").setAttribute("aria-expanded", "false");
    return true;
  }

  // ---- state and events ----

  /** The state is in the link, so that Back, reload and sharing work. */
  function read() {
    const params = new URLSearchParams(location.hash.split("?")[1] || "");
    state = { ...DEFAULTS };
    try {
      state.vs = localStorage.getItem("palinex-trends-vs") || state.vs;
    } catch {}
    for (const key of Object.keys(state)) if (params.has(key)) state[key] = params.get(key);
    if (!PRESETS.some(([key]) => key === state.vs) && !/^\d{4}-\d{2}(-\d{2})?$/.test(state.vs)) state.vs = DEFAULTS.vs;
    if (!["agent", "model", "weights"].includes(state.by)) state.by = DEFAULTS.by;
    if (!["all", "open", "closed"].includes(state.of)) state.of = DEFAULTS.of;
    if (!["tokens", "requests"].includes(state.measure)) state.measure = DEFAULTS.measure;
    const f = focus();
    const known = f && (f.group === "weights" ? WEIGHTS[f.id] : facts.daily.some((u) => ["agent", "model"].includes(f.group) && groupKey(u, f.group) === f.id));
    if (!known) state.show = "";
  }

  function save(push) {
    const [path, query = ""] = location.hash.split("?");
    const params = new URLSearchParams(query);
    for (const [key, value] of Object.entries(state)) {
      if (value === DEFAULTS[key] && key !== "vs") params.delete(key);
      else params.set(key, value);
    }
    const hash = `${path || "#/activity"}?${params}`;
    if (push) history.pushState(null, "", hash);
    else history.replaceState(null, "", hash);
  }

  function onClick(event) {
    const set = event.target.closest("[data-set]");
    const show = event.target.closest("[data-show]");
    if (!set && !show) return;
    if (set) {
      state[set.dataset.set] = set.dataset.value;
      if (set.dataset.set === "by") state.show = "";
    } else {
      state.show = state.show === show.dataset.show ? "" : show.dataset.show;
    }
    save(Boolean(show) || set.dataset.set === "show");
    // Keep the keyboard where it was.
    const again = set ? `[data-set="${set.dataset.set}"][data-value="${set.dataset.value}"]` : `[data-show="${CSS.escape(show.dataset.show)}"]`;
    draw();
    root.querySelector(again)?.focus({ preventScroll: true });
  }

  function onMove(event) {
    const box = root.querySelector(".tr-tip");
    const target = event.target.closest?.("[data-tip]");
    if (!box) return;
    box.hidden = !target || event.type === "mouseleave";
    if (box.hidden) return;
    box.innerHTML = target.dataset.tip;
    box.style.left = Math.max(8, Math.min(event.clientX + 14, innerWidth - box.offsetWidth - 8)) + "px";
    box.style.top = Math.max(8, Math.min(event.clientY + 14, innerHeight - box.offsetHeight - 8)) + "px";
  }

  function draw() {
    const p = periods(facts, range, state.vs);
    const now = measure(facts, p.now, state.measure);
    const current = p.current === p.now ? now : measure(facts, p.current, state.measure);
    const then = p.then && measure(facts, p.then, state.measure);
    const thin = then && (then.tokens < 1e5 || then.requests.length < 5);
    const solid = thin ? null : then;
    if (!calendarMonth) calendarMonth = new Date(((p.then || p.current).t1 - DAY) * 1000).toISOString().slice(0, 7);
    drawCompare(p);
    const glow = ranked(now.agent).slice(0, 2).map(([id]) => color("agent", id));
    const view = root.closest(".view");
    const scroll = view?.scrollTop || 0;
    root.style.setProperty("--glow-1", glow[0] || "transparent");
    root.style.setProperty("--glow-2", glow[1] || glow[0] || "transparent");
    root.innerHTML = `<div class="tr-measure">${segmented("measure", [["tokens", "Tokens"], ["requests", "Requests"]], "Count by")}</div>
      ${header(now, current, solid, p.name)}${focusBar(now)}${eras(now)}${usage(now, current, solid, p.name)}
      ${thenAndNow(current, then, p.name, thin)}${flow(now)}${output(now)}${byModel(now)}${counted()}<div class="tr-tip" role="status" hidden></div>`;
    if (view) view.scrollTop = scroll;
  }

  function show(options) {
    ({ facts, range, root, slot } = options);
    modelShade = {};
    const seen = {};
    for (const [id] of ranked(total(facts.daily, (u) => u[2], (u) => u[3]))) {
      const hue = makerOf(id)[2];
      modelShade[id] = seen[hue] = (seen[hue] ?? -1) + 1;
    }
    calendarMonth = null;
    read();
    if (!root.dataset.ready) {
      root.dataset.ready = "1";
      root.addEventListener("click", onClick);
      root.addEventListener("mousemove", onMove);
      root.addEventListener("mouseleave", onMove);
      document.addEventListener("pointerdown", (e) => {
        if (!slot.contains(e.target)) closeCalendar();
      });
      document.addEventListener("keydown", (e) => {
        if (e.key === "Escape" && closeCalendar()) slot.querySelector(".tr-compare-btn").focus();
      });
    }
    draw();
  }

  return { show, periods, steps, measure, modelName, change };
})();
