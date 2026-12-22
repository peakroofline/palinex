// The session view: turns recorded events into messages, thinking and tool
// calls that are easy to read. Log text can hold anything, so every function
// that returns HTML escapes the text before it adds a tag.
const PalinexSession = (() => {
  const escape = (value) =>
    String(value ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);

  // ---- Messages ----

  // Code and links are put aside first, so that no rule changes their text.
  function inline(text) {
    const aside = [];
    const keep = (html) => "\u0000" + (aside.push(html) - 1) + "\u0000";
    const link = (href, label) => keep(`<a href="${href}" target="_blank" rel="noopener noreferrer">${label}</a>`);
    let out = escape(text)
      .replace(/(`+)([^`]|[^`][\s\S]*?[^`])\1(?!`)/g, (_, ticks, code) => keep("<code>" + code + "</code>"))
      .replace(/\[([^\]\n]+)\]\((https?:\/\/[^\s)]+)\)/g, (_, label, href) => link(href, label))
      // A link to a file on the computer opens nothing here: show its name.
      .replace(/\[([^\]\n]+)\]\(((?!https?:)[^\s)]+)\)/g, (_, label, path) => keep(`<code title="${path}">${label}</code>`))
      .replace(/https?:\/\/[^\s<>\u0000]+/g, (url) => {
        const end = url.match(/(?:&quot;|&#39;|&gt;|&lt;|[.,;:!?)\]*])+$/)?.[0] || "";
        const href = end ? url.slice(0, -end.length) : url;
        return link(href, href) + end;
      })
      .replace(/\*\*(?=\S)([^\n]+?)\*\*/g, "<strong>$1</strong>")
      .replace(/(^|[\s(])\*(?=[^\s*])([^*\n]+?)\*(?![\w*])/g, "$1<em>$2</em>")
      .replace(/(^|[\s(])_(?=[^\s_])([^_\n]+?)_(?!\w)/g, "$1<em>$2</em>")
      .replace(/~~(?=\S)([^\n]+?)~~/g, "<del>$1</del>");
    // A link label can hold code.
    for (let i = 0; i < 3 && out.includes("\u0000"); i++) out = out.replace(/\u0000(\d+)\u0000/g, (_, n) => aside[n]);
    return out;
  }

  const ITEM = /^(\s*)([-*+]|\d{1,4}[.)])\s+(.*)$/;
  const cells = (line) => line.trim().replace(/^\||\|$/g, "").split("|").map((c) => c.trim());

  function list(lines) {
    const base = ITEM.exec(lines[0]);
    const ordered = /\d/.test(base[2]);
    const items = [];
    for (const line of lines) {
      const m = ITEM.exec(line);
      if (m && m[1].length <= base[1].length + 1) items.push([m[3]]);
      else items[items.length - 1].push(line);
    }
    const start = ordered ? parseInt(base[2], 10) : 1;
    const body = items.map(([first, ...rest]) => "<li>" + inline(first) + (rest.length ? markdown(dedent(rest)) : "") + "</li>").join("");
    return ordered ? `<ol${start > 1 ? ` start="${start}"` : ""}>${body}</ol>` : `<ul>${body}</ul>`;
  }

  function dedent(lines) {
    const depth = Math.min(...lines.filter((l) => l.trim()).map((l) => l.match(/^\s*/)[0].length));
    return lines.map((l) => l.slice(Number.isFinite(depth) ? depth : 0)).join("\n");
  }

  // Headings, lists, tables, quotes, code, links and emphasis.
  function markdown(text) {
    const lines = String(text ?? "").replace(/\u0000/g, "").replace(/\r\n?/g, "\n").split("\n");
    const html = [];
    let para = [];
    const flush = () => {
      if (para.length) html.push("<p>" + para.map(inline).join("<br>") + "</p>");
      para = [];
    };
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i];
      const fence = line.match(/^\s*(`{3,}|~{3,})(.*)$/);
      if (fence && !fence[2].includes("`")) {
        flush();
        const code = [];
        const closes = (l) => l.trim().startsWith(fence[1]) && !l.trim().slice(fence[1].length).trim();
        while (++i < lines.length && !closes(lines[i])) code.push(lines[i]);
        html.push("<pre><code>" + escape(code.join("\n")) + "</code></pre>");
        continue;
      }
      const heading = line.match(/^(#{1,6})\s+(.+?)\s*#*$/);
      if (heading) {
        flush();
        html.push(`<p class="md-heading md-h${heading[1].length}">${inline(heading[2])}</p>`);
        continue;
      }
      if (/^\s*([-*_])(\s*\1){2,}\s*$/.test(line)) {
        flush();
        html.push("<hr>");
        continue;
      }
      if (ITEM.test(line)) {
        flush();
        const block = [line];
        while (i + 1 < lines.length) {
          const next = lines[i + 1];
          const more = ITEM.test(next) || /^\s{2,}\S/.test(next) || (!next.trim() && (ITEM.test(lines[i + 2] || "") || /^\s{2,}\S/.test(lines[i + 2] || "")));
          if (!more) break;
          block.push(next);
          i++;
        }
        html.push(list(block));
        continue;
      }
      if (/^\s*>/.test(line)) {
        flush();
        const quote = [line];
        while (/^\s*>/.test(lines[i + 1] || "")) quote.push(lines[++i]);
        html.push("<blockquote>" + markdown(quote.map((l) => l.replace(/^\s*> ?/, "")).join("\n")) + "</blockquote>");
        continue;
      }
      if (line.includes("|") && /^\s*\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)+\|?\s*$/.test(lines[i + 1] || "")) {
        flush();
        const row = (tag, l) => "<tr>" + cells(l).map((c) => `<${tag}>${inline(c)}</${tag}>`).join("") + "</tr>";
        const head = row("th", line);
        const rows = [];
        i++;
        while ((lines[i + 1] || "").includes("|")) rows.push(row("td", lines[++i]));
        html.push(`<div class="md-table"><table><thead>${head}</thead><tbody>${rows.join("")}</tbody></table></div>`);
        continue;
      }
      if (line.trim()) para.push(line);
      else flush();
    }
    flush();
    return html.join("");
  }

  // Agents put their own text around a request. "context" is that text.
  function splitContext(text) {
    let rest = String(text ?? "").trimStart();
    const context = [];
    for (;;) {
      if (rest.startsWith("# AGENTS.md instructions") && rest.includes("</INSTRUCTIONS>")) {
        const end = rest.indexOf("</INSTRUCTIONS>") + 15;
        context.push(rest.slice(0, end));
        rest = rest.slice(end).trimStart();
        continue;
      }
      const tag = rest.match(/^<([a-z][\w:]*[-_][\w:-]*)(?:\s[^>]*)?>/i);
      if (!tag) break;
      const close = "</" + tag[1] + ">";
      const end = rest.indexOf(close);
      if (/^user_(request|query)$/i.test(tag[1])) {
        const inner = end < 0 ? rest.slice(tag[0].length) : rest.slice(tag[0].length, end);
        if (end >= 0 && rest.slice(end + close.length).trim()) context.push(rest.slice(end + close.length).trim());
        rest = inner.trim();
        continue;
      }
      if (end < 0) {
        context.push(rest);
        rest = "";
        break;
      }
      context.push(rest.slice(0, end + close.length));
      rest = rest.slice(end + close.length).trimStart();
    }
    return { context: context.join("\n"), text: rest };
  }

  // A cut message can still have all that the user typed, with only the text of
  // the agent cut.
  function hasWholeRequest(text) {
    return /^\s*<user_(request|query)>[\s\S]*<\/user_\1>/i.test(text || "");
  }

  // ---- Tool calls ----

  const COMMAND = ["command", "CommandLine", "cmd", "script", "code"];
  const FILE = ["file_path", "filePath", "TargetFile", "targetFile", "target_file", "AbsolutePath", "relativeWorkspacePath", "path", "Path", "notebook_path"];
  const QUERY = ["pattern", "Query", "query", "globPattern", "glob_pattern", "regex"];
  const FOLDER = ["path", "SearchPath", "DirectoryPath", "dir_path", "directory", "SearchDirectory"];
  const TASK = ["description", "task_name", "task", "prompt", "message", "Prompt"];
  const OLD = ["old_string", "oldString", "TargetContent", "Target", "old_str"];
  const NEW = ["new_string", "newString", "ReplacementContent", "Replacement", "new_str"];
  const TEXT = ["content", "contents", "CodeContent", "Content", "file_text"];

  function kindOf(name) {
    const n = String(name || "").toLowerCase().split(/[./]/).pop();
    if (/todo|plan/.test(n)) return "Plan";
    if (/bash|shell|exec|terminal|run_command|pwsh|run_code|run_script|^js$/.test(n)) return "Run";
    if (/edit|replace|patch/.test(n)) return "Edit";
    if (/write|create_file/.test(n)) return "Write";
    if (/web_?fetch|fetch_url|read_url/.test(n)) return "Fetch";
    if (/grep|search|glob|find/.test(n)) return "Search";
    if (/list_?dir|list_files|^ls$/.test(n)) return "List";
    if (/read|view/.test(n)) return "Read";
    if (/^(sub_?)?agent$|^task$|^spawn|^(invoke|start|create|run)_?(sub_?)?agent/.test(n)) return "Agent";
    return "";
  }

  // The arguments as an object. The preview of long arguments is cut JSON:
  // the complete values in it are still readable.
  function parseArgs(content) {
    const text = String(content ?? "").trim();
    if (!text.startsWith("{")) return null;
    try {
      return JSON.parse(text);
    } catch {}
    const found = {};
    for (const m of text.matchAll(/"([\w-]+)"\s*:\s*("(?:[^"\\]|\\.)*")/g)) {
      if (m[1] in found) continue;
      try {
        found[m[1]] = JSON.parse(m[2]);
      } catch {}
    }
    // The value that the cut ends, without a half escape at its end.
    const cut = text.match(/"([\w-]+)"\s*:\s*"((?:[^"\\]|\\.)*)\\?$/);
    if (cut && !(cut[1] in found)) {
      try {
        found[cut[1]] = JSON.parse('"' + cut[2].replace(/\\u[0-9a-f]{0,3}$/i, "") + '"');
      } catch {}
    }
    return found;
  }

  function pick(args, keys) {
    for (const key of keys) {
      const value = args?.[key];
      if (typeof value === "string" && value.trim()) return value;
      if (Array.isArray(value) && value.length && value.every((v) => typeof v === "string")) {
        // ["bash", "-lc", "make test"]
        return /^-\w*c$/.test(value[1] || "") ? value.slice(2).join(" ") : value.join(" ");
      }
    }
    return "";
  }

  const oneLine = (text, max = 160) => {
    const line = String(text ?? "").trim().split("\n").find((l) => l.trim()) || "";
    return line.length > max ? line.slice(0, max) + "…" : line.trim();
  };

  function shortPath(path, cwd) {
    const clean = String(path).replace(/^file:\/\/\/?(?=[A-Za-z]:|\/)/, "").replace(/\\/g, "/");
    const base = String(cwd || "").replace(/\\/g, "/").replace(/\/$/, "");
    return base && clean.toLowerCase().startsWith(base.toLowerCase() + "/") ? clean.slice(base.length + 1) : clean;
  }

  const patchFiles = (patch) => [...String(patch).matchAll(/^\*\*\* (?:Update|Add|Delete) File: (.+)$/gm)].map((m) => m[1].trim());

  // One line that says what a call did.
  function summarize(name, content, cwd) {
    const args = parseArgs(content);
    const kind = kindOf(name);
    const plain = args ? "" : content;
    const patch = pick(args, ["patch", "patchText", "input"]) || plain;
    if (kind === "Edit" && patchFiles(patch).length) {
      const files = patchFiles(patch).map((f) => shortPath(f, cwd));
      return { kind, text: files[0] + (files.length > 1 ? ` and ${files.length - 1} more` : "") };
    }
    const file = pick(args, FILE);
    let text = "";
    if (kind === "Run") text = pick(args, COMMAND);
    else if (kind === "Search") {
      const folder = pick(args, FOLDER);
      text = pick(args, QUERY);
      if (text && folder) text += " in " + shortPath(folder, cwd);
    } else if (kind === "Agent") text = pick(args, TASK);
    else if (kind === "List") text = pick(args, FOLDER) && shortPath(pick(args, FOLDER), cwd);
    else if (kind === "Fetch") text = pick(args, ["url", "Url"]);
    else if (file) text = shortPath(file, cwd);
    // The file name can come after a long text. See loadCallNames.
    if (!text && (kind === "Edit" || kind === "Write") && args) return { kind, text: "", noFile: true };
    if (!text) text = pick(args, [...COMMAND, ...QUERY, "url", ...TASK]) || plain || (args && Object.keys(args).length ? content : "");
    return { kind, text: oneLine(text) };
  }

  // ---- Diffs ----

  // Changed lines of two texts, with three lines around each change.
  function lineDiff(before, after) {
    const a = before ? String(before).replace(/\r/g, "").split("\n") : [];
    const b = after ? String(after).replace(/\r/g, "").split("\n") : [];
    let top = 0;
    while (top < a.length && top < b.length && a[top] === b[top]) top++;
    let end = 0;
    while (end < a.length - top && end < b.length - top && a[a.length - 1 - end] === b[b.length - 1 - end]) end++;
    const x = a.slice(top, a.length - end);
    const y = b.slice(top, b.length - end);
    const rows = a.slice(0, top).map((text) => [" ", text]);
    if (x.length * y.length > 400_000) {
      // Too long to compare line by line.
      rows.push(...x.map((t) => ["-", t]), ...y.map((t) => ["+", t]));
    } else {
      const w = y.length + 1;
      const common = new Uint32Array((x.length + 1) * w);
      for (let i = x.length - 1; i >= 0; i--) {
        for (let j = y.length - 1; j >= 0; j--) {
          common[i * w + j] = x[i] === y[j] ? common[(i + 1) * w + j + 1] + 1 : Math.max(common[(i + 1) * w + j], common[i * w + j + 1]);
        }
      }
      let i = 0;
      let j = 0;
      while (i < x.length || j < y.length) {
        if (i < x.length && j < y.length && x[i] === y[j]) {
          rows.push([" ", x[i++]]);
          j++;
        } else if (j >= y.length || (i < x.length && common[(i + 1) * w + j] >= common[i * w + j + 1])) rows.push(["-", x[i++]]);
        else rows.push(["+", y[j++]]);
      }
    }
    rows.push(...a.slice(a.length - end).map((text) => [" ", text]));
    return rows;
  }

  function trimContext(rows) {
    const near = new Set();
    rows.forEach(([sign], i) => {
      if (sign !== " ") for (let k = i - 3; k <= i + 3; k++) near.add(k);
    });
    const out = [];
    rows.forEach((row, i) => {
      if (near.has(i)) out.push(row);
      else if (near.has(i - 1)) out.push(["@", "…"]);
    });
    if (out[out.length - 1]?.[0] === "@") out.pop();
    return out;
  }

  // The changes of an edit call, or null when it does not record them.
  function editRows(name, content) {
    if (kindOf(name) !== "Edit") return null;
    const args = parseArgs(content);
    const patch = pick(args, ["patch", "patchText", "input"]) || (args ? "" : String(content ?? ""));
    if (/^(\*\*\* |@@|diff --git|--- )/m.test(patch)) {
      return patch.replace(/\r/g, "").split("\n").map((l) => {
        if (/^(\*\*\* |@@|diff |index |--- |\+\+\+ )/.test(l)) return ["@", l];
        return /^[+-]/.test(l) ? [l[0], l.slice(1)] : [" ", l.replace(/^ /, "")];
      });
    }
    const edits = [args?.edits, args?.Edits, args?.ReplacementChunks].find(Array.isArray) || [args];
    const rows = [];
    for (const edit of edits) {
      const has = (keys) => keys.some((k) => typeof edit?.[k] === "string");
      if (!has(OLD) && !has(NEW)) continue;
      if (rows.length) rows.push(["@", "…"]);
      const text = (keys) => edit[keys.find((k) => typeof edit[k] === "string")] || "";
      rows.push(...trimContext(lineDiff(text(OLD), text(NEW))));
    }
    return rows.length ? rows : null;
  }

  function diffHtml(rows) {
    const css = { "+": "add", "-": "del", "@": "gap", " ": "same" };
    return rows.map(([sign, text]) => `<span class="diff-${css[sign]}">${sign === "@" ? "" : sign} ${escape(text)}\n</span>`).join("");
  }

  // What a call was asked to do, for the opened call.
  function inputHtml(name, content) {
    const rows = editRows(name, content);
    if (rows) return diffHtml(rows);
    const args = parseArgs(content);
    if (!args) return escape(content);
    const kind = kindOf(name);
    const main = kind === "Run" ? pick(args, COMMAND) : kind === "Write" ? pick(args, TEXT) : "";
    if (main) return escape(main);
    return Object.entries(args)
      .map(([key, value]) => `<b>${escape(key)}</b> ${escape(typeof value === "string" ? value : JSON.stringify(value, null, 2))}`)
      .join("\n");
  }

  // ---- Blocks ----

  const ms = (event) => {
    const time = event?.timestamp ? Date.parse(event.timestamp) : NaN;
    return Number.isNaN(time) ? null : time;
  };

  function duration(value) {
    if (!(value > 0)) return "";
    const s = value / 1000;
    if (s < 10) return s.toFixed(1) + " s";
    if (s < 60) return Math.round(s) + " s";
    const minutes = Math.round(s / 60);
    if (minutes < 60) return s < 600 && Math.round(s) % 60 ? Math.floor(s / 60) + " min " + (Math.round(s) % 60) + " s" : minutes + " min";
    if (minutes < 60 * 48) return Math.floor(minutes / 60) + " h" + (minutes % 60 ? " " + (minutes % 60) + " min" : "");
    return Math.round(minutes / 1440) + " days";
  }

  // Which subagent a call started: the call or its result names it, or the
  // subagent started while the call ran.
  function linkChildren(calls, children) {
    const free = new Map(children.map((c) => [c.id, c]));
    const take = (call, child) => {
      if (!child) return;
      call.children.push(child);
      free.delete(child.id);
    };
    const rawId = (child) => child.id.split(/[:/]/).pop().replace(/^agent-/, "");
    const spawns = calls.filter((c) => c.kind === "Agent");
    for (const call of spawns) {
      const text = (call.call?.content || "") + "\n" + (call.result?.content || "");
      // One call can start more than one.
      for (const c of [...free.values()]) if (rawId(c).length >= 6 && text.includes(rawId(c))) take(call, c);
    }
    for (const call of spawns) {
      if (call.children.length || ms(call.call) === null) continue;
      const from = ms(call.call) - 1000;
      const to = Math.max(ms(call.result) || 0, from + 60_000);
      const during = [...free.values()].filter((c) => Date.parse(c.started_at) >= from && Date.parse(c.started_at) <= to);
      take(call, during.sort((a, b) => Date.parse(a.started_at) - Date.parse(b.started_at))[0]);
    }
  }

  function buildBlocks(detail) {
    const events = detail?.events || [];
    const results = [...events, ...(detail?.later_results || [])].filter((e) => e.event_type === "tool_result");
    const used = new Set();
    const byId = new Map();
    for (const r of results) if (r.tool_call_id) byId.set(r.tool_call_id, [...(byId.get(r.tool_call_id) || []), r]);
    const resultOf = (call) => {
      // Some agents use an id more than once in a session.
      let found = byId.get(call.tool_call_id)?.find((r) => !used.has(r.id) && r.seq > call.seq);
      // Older logs have no ids: take the next result of the same tool.
      if (!found && !call.tool_call_id) {
        found = results.find((r) => !used.has(r.id) && !r.tool_call_id && r.seq > call.seq && (!r.tool_name || r.tool_name === call.tool_name));
      }
      if (!found) return null;
      used.add(found.id);
      return found;
    };

    const blocks = [];
    const calls = [];
    let group = null;
    let batch = [];
    const endBatch = () => {
      if (batch.length > 1) batch[0].together = batch.length;
      batch = [];
    };
    const tools = () => {
      if (!group) blocks.push((group = { key: "", type: "tools", calls: [] }));
      return group;
    };
    const add = (call) => {
      const at = call.call || call.result;
      call.key = "c" + at.seq;
      call.children = [];
      call.time = at.timestamp;
      call.failed = Boolean(call.call?.is_error || call.result?.is_error);
      call.took = duration(ms(call.result) - ms(call.call));
      tools().calls.push(call);
      calls.push(call);
      group.key ||= "t" + at.seq;
    };
    for (const ev of events) {
      if (ev.event_type === "tool_use") {
        const call = { call: ev, result: resultOf(ev), name: ev.tool_name || "tool", ...summarize(ev.tool_name, ev.content, detail.cwd) };
        add(call);
        batch.push(call);
        continue;
      }
      endBatch();
      if (ev.event_type === "tool_result" || ev.role === "tool") {
        // A result whose call is on the page before this one.
        if (!used.has(ev.id)) add({ call: null, result: ev, name: ev.tool_name || "Result", kind: "", text: oneLine(ev.content) });
        continue;
      }
      group = null;
      if (ev.event_type !== "message") {
        blocks.push({ key: "e" + ev.seq, type: "note", label: ev.event_type === "thinking" ? "Thinking" : ev.event_type, event: ev, text: ev.content || "" });
        continue;
      }
      const { context, text } = ev.role === "assistant" ? { context: "", text: ev.content || "" } : splitContext(ev.content);
      if (context) blocks.push({ key: "x" + ev.seq, type: "note", label: "Context added by the agent", event: ev, text: context });
      if (text || !context) blocks.push({ key: "e" + ev.seq, type: "message", event: ev, text, whole: hasWholeRequest(ev.content) });
    }
    endBatch();
    // A tool call does not start the later sessions of a thread.
    linkChildren(calls, (detail?.children || []).filter((c) => c.parent_kind !== "thread"));
    return blocks;
  }

  return { escape, markdown, splitContext, kindOf, summarize, lineDiff, editRows, diffHtml, inputHtml, duration, linkChildren, buildBlocks };
})();

// The part of the page component that belongs to the session view.
const palinexSessionView = {
  sessionBlocks: [],
  openCalls: {},
  rawCalls: {},
  fullTexts: {},
  loadingTexts: {},
  openChildren: {},
  childSessions: {},

  resetSessionBlocks() {
    this.openCalls = {};
    this.rawCalls = {};
    this.fullTexts = {};
    this.loadingTexts = {};
    this.sessionBlocks = PalinexSession.buildBlocks(this.selectedSession);
    this.loadCallNames();
  },

  // A session that grows. Blocks that are the same stay the same objects, so
  // the page keeps them, with a selection in their text. A small log is stored
  // again in full, which gives its events new ids.
  updateSessionBlocks() {
    const text = (block) => JSON.stringify(block, (key, value) => (key === "id" ? undefined : value));
    const events = (block) => [block.event, ...(block.calls || []).flatMap((c) => [c.call, c.result])];
    const before = new Map(this.sessionBlocks.map((b) => [b.key, b]));
    this.sessionBlocks = PalinexSession.buildBlocks(this.selectedSession).map((block) => {
      const old = before.get(block.key);
      if (!old) return block;
      const now = events(block);
      events(old).forEach((ev, i) => {
        const id = now[i]?.id;
        if (!ev || !id || ev.id === id) return;
        if (ev.id in this.fullTexts) this.fullTexts[id] = this.fullTexts[ev.id];
        ev.id = id;
      });
      return text(old) === text(block) ? old : block;
    });
    this.loadCallNames();
  },

  // The start of a long edit does not always hold the name of the file.
  async loadCallNames() {
    const blocks = this.sessionBlocks;
    const cwd = this.selectedSession?.cwd;
    const calls = blocks.flatMap((b) => b.calls || []).filter((c) => c.noFile && c.call?.is_cut && c.call.full_len < 400_000);
    for (const call of calls) {
      if (this.sessionBlocks !== blocks) return;
      const { text } = await fetchJson("/api/events/" + call.call.id + "/body").catch(() => ({}));
      if (text) call.text = PalinexSession.summarize(call.name, text, cwd).text;
    }
  },

  // The text of an event: the start of it, or all of it after a load.
  eventText(ev) {
    return this.fullTexts[ev.id] ?? ev.content ?? "";
  },

  isPartial(ev) {
    return Boolean(ev?.is_cut) && !(ev.id in this.fullTexts);
  },

  async loadFullText(ev) {
    if (!this.isPartial(ev) || this.loadingTexts[ev.id]) return;
    this.loadingTexts = { ...this.loadingTexts, [ev.id]: true };
    try {
      const { text } = await fetchJson("/api/events/" + ev.id + "/body");
      this.fullTexts = { ...this.fullTexts, [ev.id]: text };
    } catch (err) {
      this.setToast("Could not load the full text: " + err.message, true);
    } finally {
      this.loadingTexts = { ...this.loadingTexts, [ev.id]: false };
    }
  },

  showAllLabel(ev) {
    return this.loadingTexts[ev.id] ? "Loading…" : "Show all" + (ev.full_len ? " (" + formatNumber(ev.full_len) + " characters)" : "");
  },

  isLongBlock(block) {
    return (this.isPartial(block.event) && !block.whole) || block.text.length > LONG_EVENT_CHARS;
  },

  messageHtml(block) {
    if (!this.isEventExpanded(block.key)) {
      const cut = this.isLongBlock(block);
      return PalinexSession.markdown(block.text.slice(0, LONG_EVENT_CHARS) + (cut ? "\n…" : ""));
    }
    const full = this.eventText(block.event);
    return PalinexSession.markdown(block.event.role === "assistant" ? full : PalinexSession.splitContext(full).text);
  },

  async toggleMessage(block) {
    if (!this.isEventExpanded(block.key)) await this.loadFullText(block.event);
    this.toggleEvent(block.key);
  },

  async toggleCall(call) {
    const open = !this.openCalls[call.key];
    this.openCalls = { ...this.openCalls, [call.key]: open };
    // A diff needs the whole call.
    if (open && call.call) await this.loadFullText(call.call);
  },

  callInputHtml(call) {
    const text = this.eventText(call.call);
    return this.rawCalls[call.key] ? PalinexSession.escape(text) : PalinexSession.inputHtml(call.name, text);
  },

  // Dollars, and what is missing from them.
  sessionCost(s) {
    const cost = Number(s?.estimated_cost_usd || 0);
    if (s?.unpriced) return cost > 0 ? formatUsd(cost) + "+" : "no price";
    return formatUsd(cost);
  },

  sessionCostTitle(s) {
    return s?.unpriced ? "Some tokens are of a model without a known price. They are not in this cost." : "Estimate at API list prices, not your bill.";
  },

  sessionTokens() {
    const d = this.selectedSession;
    if (!d) return "";
    const s = d.session;
    const cached = Number(d.cache_read_tokens || 0) + Number(d.cache_write_tokens || 0);
    const total = Number(s.input_tokens || 0) + Number(s.output_tokens || 0) + cached;
    if (!total) return "no tokens recorded";
    return formatCompact(total) + " tokens" + (cached ? " (" + Math.floor((100 * cached) / total) + "% cached)" : "");
  },

  sessionDuration() {
    const s = this.selectedSession?.session;
    return s ? PalinexSession.duration(Date.parse(s.ended_at) - Date.parse(s.started_at)) : "";
  },

  sessionGit() {
    const d = this.selectedSession;
    return [d?.git_branch, d?.git_commit?.slice(0, 8)].filter(Boolean).join(" @ ");
  },

  sessionGitTitle() {
    const source = this.selectedSession?.git_source;
    if (source === "observed") return "Read from the folder during a scan, soon after the session";
    return source === "t3_code" ? "Recorded by T3 Code" : "Recorded by the agent";
  },

  // ---- Subagents and later sessions of a thread ----

  childrenLabel(s) {
    const later = s?.continued_count || 0;
    const subagents = (s?.child_count || 0) - later;
    return [subagents && pluralize(subagents, "subagent"), later && "continued in " + pluralize(later, "session")].filter(Boolean).join(", ");
  },

  // Sessions of one thread have one title, so the agent tells them apart.
  linkedTitle(s, kind) {
    const title = this.headingText(s?.title || s?.id || "");
    return kind === "thread" ? this.sourceLabel(s.source_name) + " · " + title : title;
  },

  // They show under the session that they come from. A search or a sort
  // looks at every session by itself.
  isSessionListNested() {
    return !this.sessionText.trim() && !this.sessionSort && !this.sessionFilter.quality;
  },

  sessionRows() {
    const rows = [];
    const add = (s, depth) => {
      rows.push({ s, depth });
      if (this.openChildren[s.id]) for (const child of this.childSessions[s.id] || []) add(child, depth + 1);
    };
    for (const s of this.sessions) add(s, 0);
    return rows;
  },

  async toggleChildren(s) {
    const open = !this.openChildren[s.id];
    if (open && !this.childSessions[s.id]) {
      try {
        const rows = await fetchJson("/api/sessions?limit=200&parent=" + encodeURIComponent(s.id));
        this.childSessions = { ...this.childSessions, [s.id]: rows };
      } catch (err) {
        this.setToast("Could not load the sessions below this one: " + err.message, true);
        return;
      }
    }
    this.openChildren = { ...this.openChildren, [s.id]: open };
  },
};
