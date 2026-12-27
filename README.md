<h1 align="center">Palinex</h1>

<p align="center">A local history of your coding agents, used to make the next session better.</p>

<p align="center">
  <a href="#install"><strong>Install</strong></a> ·
  <a href="#the-app">App</a> ·
  <a href="#command-line">CLI</a> ·
  <a href="#connect-an-agent">MCP</a> ·
  <a href="./docs/README.md">Docs</a>
</p>

<!-- Add a screenshot of the app here:
<p align="center">
  <img src="./.github/readme/hero.png" width="100%" alt="Palinex with usage by model and a project handoff" />
</p>
-->

Your coding agents write a log of each session to your disk. The log has the model, the tokens, the commands that worked, and the errors. Palinex reads these logs into one local database. It shows you where your tokens and time go. It gives the next agent what earlier sessions learned. It tests models on tasks from your own work.

Palinex is one Rust binary. It has a native app and terminal commands. It runs on your computer and needs no account.

## What you get

- **One history for all agents.** Sessions from 10 coding agents are in one place. One search covers projects, session titles, messages and fixes.
- **Correct usage.** Tokens are counted once for each request, also for subagents and resumed sessions. You see tokens and estimated cost by agent, model, project and day.
- **Handoffs.** `palinex resume` writes a short brief for the current project: the open work, the files, the build and test commands, and the fixes that worked. Give it to the next agent, or let the agent get it over MCP.
- **Recall.** `palinex recall` finds commands, fixes and decisions from earlier sessions.
- **Doctor.** Finds problems that occur again and again in your history, such as a build step that always fails first. It tells you how to fix the problem and how to check the fix.
- **Model tests on your work.** Give the same tasks to coding agents or API models. Hidden unit tests check the answers. You see who passed, the cost and the time.
- **Trends.** Usage over any period, compared with an earlier period. Open and closed models, models by agent, and commits by project.

## Install

Download the installer for your system from [Releases](https://github.com/peakroofline/palinex/releases):

| System | File |
| --- | --- |
| Windows | `PalinexApp-win-Setup.exe` |
| macOS (Apple silicon) | `PalinexApp-osx-Setup.pkg` |
| Linux (x64) | `PalinexApp.AppImage` |

The installers are not signed yet. Windows and macOS show a warning when you open them.

The `palinex-*.zip` and `palinex-*.tar.gz` files have only the program. They do not update themselves.

**Updates.** An installed Palinex looks at its GitHub releases every 6 hours and downloads a new version. It asks before it installs it. During an update, Palinex closes, and agents that use Palinex lose the connection until you restart them. To stop this, turn off **Automatic updates** in **Settings**.

**From 0.3.1 or earlier.** Quit the earlier Palinex, run the installer, and delete the earlier file. Your history stays. Then connect your agents again, because the path of the program is different. The guide on Home shows the commands.

To build from source, install [Rust](https://rustup.rs), then run:

```bash
git clone https://github.com/peakroofline/palinex.git
cd palinex
cargo build --release
```

Start Palinex:

```bash
./target/release/palinex
```

On Windows, use `.\target\release\palinex.exe`. Palinex also reads the agents that you use in WSL. See [WSL](./docs/configuration.md#wsl).

The app continues to read new messages when you close its window. Right-click the tray icon to pause it or to quit. If scrolling is slow, turn off **Glass** in **Settings**.

The app needs a screen. On a computer without one, use the [terminal commands](#command-line). Palinex has no browser version since 0.3.2.

Palinex scans your agent logs when it starts. The first scan can take some minutes for a long history. Home shows its progress, and a short guide that you can hide. After that, Palinex reads new messages while your agents write them.

## The app

- **Home.** The latest handoff for your project, the problems that Doctor found, and charts of usage and cost.
- **Work.** Projects on the left. The selected project on the right, with its overview, handoff, context files and sessions. Open a session to read the full transcript with its tool calls.
- **Compare models.** Run the same tasks in coding agents or API models. A quick set and a hard set of Python tasks are included. You can also make tasks from a description, a session, a file or a past commit. Commit replay rebuilds a past fix and checks that its tests fail before the fix and pass after it.
- **Doctor.** Problems that repeat in your history, with a fix and a check for each.
- **Trends.** Tokens and time over 24 hours, 7, 30 or 90 days, a year, or all time. Compare with an earlier period or with a month that you select on a calendar. Click an agent or a model to see only its data.
- **Settings.** API keys, the agents to read, and the projects to hide.

## Command line

```bash
palinex                      # open the app and scan
palinex --no-scan            # open the app without the full scan at the start
palinex scan                 # scan, then stop
palinex scan --wsl           # on Windows: also start and read stopped WSL systems
palinex status               # show what Palinex knows about this project
palinex resume               # print a handoff for this project
palinex recall "<query>"     # find earlier commands, fixes and decisions
palinex doctor               # show the problems that repeat
palinex init                 # show project knowledge and agent setup
palinex mcp                  # run the MCP server for coding agents
```

The project commands use the project of the current folder, also in subfolders and Git worktrees. [Command line](./docs/cli.md) has all the options.

## Connect an agent

```bash
claude mcp add palinex -- palinex mcp    # Claude Code
codex mcp add palinex -- palinex mcp     # Codex
```

These commands work when `palinex` is on your `PATH`. The guide on Home and `palinex init` show them with the full path of your binary.

The agent gets two tools. `palinex_context` gives project context at the start of a task. `palinex_recall` finds a fix when a command fails. The answers contain only data from the project in the current folder.

## Supported agents

| Agent | Log format |
| --- | --- |
| Claude Code | JSONL |
| Codex CLI | JSONL, also compressed and archived |
| OpenCode | SQLite |
| Antigravity (app, CLI and IDE) | JSONL and SQLite |
| Pi | JSONL |
| DeepSeek Harness | JSONL, zstd and SQLite |
| GitHub Copilot CLI | JSONL |
| Hermes Agent | SQLite and JSONL |
| Cursor | SQLite |
| Mistral Vibe | JSON and JSONL |

Palinex opens agent databases read-only. It keeps its own database in your app data folder, never in a project. Gemini CLI is retired, but Palinex still reads its old logs.

[T3 Code](https://github.com/pingdotgg/t3code) runs some of these agents. Palinex reads its threads, and shows the sessions of one thread together with the title and branch from T3 Code. The tokens still come from the log of each agent.

## How cost is counted

Each agent records the tokens of each request: new input, cached input, cache writes and output. Palinex prices each request with the [LiteLLM](https://github.com/BerriAI/litellm) price list. If the agent recorded a cost, Palinex uses that cost.

Palinex downloads this price list once a day while it runs, and again when it finds a model without a price. The request sends nothing about you or your models. When a price changes, Palinex calculates the stored costs again. To stop the downloads, turn off daily updates in **Settings**, or set `PALINEX_PRICE_UPDATE=off`. Palinex then uses the list that it already has.

The result is an estimate at API list prices. It is not your bill, and subscriptions are not included. A model that is not on the price list counts as $0, and its tokens show as unpriced. Hermes, and Copilot CLI for input tokens, record only a total for each session. A Copilot CLI session that did not close normally shows only its output tokens.

## Optional keys

Most of Palinex works with no key. Keys add these features:

- **Fireworks.** Run model tests on open-weight models, including the Nexus router. Generate context files and tasks.
- **OpenRouter.** Run model tests on more models. Audit a session with raven-1 to find loops, ignored instructions and incomplete work. See [Audit a session with raven-1](./docs/raven-1.md).

Add keys in **Settings**, or set `FIREWORKS_API_KEY` and `OPENROUTER_API_KEY`. Palinex removes secrets from the data before it sends it.

## Why this exists

Each new agent session starts from zero. The agent finds the build steps again, makes the same mistakes again, and uses tokens to do it. The information to prevent this is already on your disk, in logs that nobody reads.

Palinex is a start at using those logs. Work that comes next:

- **Memory that stays correct.** Keep each fix with its evidence. Mark a fix as old when a later session shows that it no longer works.
- **Tasks you can run again.** Record the start commit, the request and the check command while you work. Then you can try a failed task again on a new model.
- **Model advice from your results.** Suggest a model for each type of task from your own pass rates, time and cost.
- **Data for fine-tuning.** Export tasks that a test can check, as training data for your own model.

## Documentation

- [Command line and MCP](./docs/cli.md)
- [Configuration](./docs/configuration.md)
- [Audit a session with raven-1](./docs/raven-1.md)
- [Known limitations](./docs/limitations.md)
- [Development and testing](./docs/development.md)

## Contributing

Palinex was built with help from coding agents. Contributions from people and their agents are welcome.

- Open an issue before a large change.
- Keep pull requests small and focused. Add tests when behavior changes.
- Read [CONTRIBUTING.md](./CONTRIBUTING.md) before you open an issue or a pull request.
- Report security problems privately. See [SECURITY.md](./SECURITY.md).

## License

MIT. See [LICENSE](./LICENSE).

The usage page design, pricing rules and usage readers for Antigravity, Codex and OpenCode are adapted from [T3 Code](https://github.com/pingdotgg/t3code) (MIT). Prices come from [LiteLLM](https://github.com/BerriAI/litellm) (MIT). Logos come from [@lobehub/icons-static-svg](https://github.com/lobehub/lobe-icons) (MIT). Open-weight flags come from [models.dev](https://github.com/sst/models.dev) (MIT). The app uses [Rune](https://github.com/anomalyco/rune) (MIT) and [Velopack](https://github.com/velopack/velopack) (MIT). See [NOTICE](./NOTICE).
