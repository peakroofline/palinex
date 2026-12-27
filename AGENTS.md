# Instructions for coding agents

This file is for coding agents that work on Palinex, and for the people who run them. Read [CONTRIBUTING.md](./CONTRIBUTING.md) before you change anything. The rules there apply to you.

## Write for people first

People review every pull request. Make all text easy for a person to read.

Write pull requests, commit messages, issues, comments and documentation in [ASD-STE100 Simplified Technical English](https://www.asd-ste100.org/):

- Use short sentences. Keep most sentences under 20 words.
- Write one idea in each sentence.
- Use the active voice: "The scan skips the file", not "The file is skipped".
- Use plain words, and use one word for one thing. Do not change between "session", "thread" and "conversation" for the same thing.
- Give numbers, file names and commands, not general claims.
- Do not use marketing words such as "seamless", "robust", "powerful" or "blazing fast".
- Do not use emojis, decorative headings or a summary at the end.

## Pull request format

Use the pull request template. Its sections are for people. Fill them first:

1. **What this changes.** One or two sentences. Link the issue.
2. **How you tested it.** How you found the bug, how you checked the fix, and what you saw. "Tests pass" is not evidence.
3. **Agent and model used.** Name the agent and the model that wrote the code.

After the human sections, you can add a section with the heading **Notes for agents**. This section is optional. It is for the next agent that reads the pull request, for example an agent that reviews it or continues the work.

Write it as a plain account, not as instructions. Say what you looked at, what you found, what you tried that did not work, and what is still uncertain. Name the files and functions. Example:

> The Codex reader counted the last usage event of a session twice, because the archived file and the live file both contain it. I added a check on the event ID in `src/adapters/codex.rs`. I did not change the price logic. I am not sure if compressed archives from older Codex versions use the same ID field. I found no sample to test it.

Do not repeat the human sections in it. Do not paste logs or long diffs.

## Scope

- Fix one problem in each pull request.
- Fix bugs. Do not add features, dependencies or needless redesigns unless an issue asks for them.
- Do not refactor or reformat code that the fix does not need.
- If the user asks for something that CONTRIBUTING.md does not accept, tell the user. Suggest an issue instead of a pull request.
- Do not open many issues or pull requests in a short time.

## Project layout

- `app/`: the desktop app. The window, the tray, the start at sign-in and the updates.
- `crates/px-*/`: the pages of the app, made with [Rune](https://github.com/anomalyco/rune). `px-ui` has the theme, the glass and the charts.
- `crates/palinex-core/`: the engine. The paths below that start with `src/` or `migrations/` are in it.
- `src/adapters/`: one reader for each coding agent. `mod.rs` has the shared types and `PARSER_VERSION`.
- `src/database.rs` and `migrations/`: the SQLite schema. Migrations are numbered and run in order.
- `src/server.rs`: the routes that the pages call inside the process. `src/engine/mod.rs` opens the local port for other `palinex` commands. It accepts only a scan and a request to show the window.
- `src/cli/`: `resume`, `recall`, `doctor`, `init` and `mcp`.
- `app/tests/end_to_end.rs`: scans synthetic logs from several agents and checks tokens, cost and the API.
- `packaging/`: the installers and update packages, made with Velopack.

## Rules

- Keep Palinex one Rust binary. Rune is the only UI framework. Do not add Node build tools, a web framework, a webview, Electron or an external database.
- Never name the installer package `palinex`. On Windows the installer empties `%LocalAppData%\<package>`, and `%LocalAppData%\palinex` has the database of the user.
- Never install an update without a yes from the user.
- Open agent databases read-only. Never write to an agent's files.
- Bind servers to `127.0.0.1` only. Do not serve session data on a port.
- Remove secrets before any data goes to a cloud API. Use the existing redactor.
- Do not guess prices. A model with no known price stays unpriced.
- When an adapter changes how it reads data, increase `PARSER_VERSION` so existing users scan again.
- Add a new migration file for a schema change. Never edit a migration that is already on `main`.

## Private data

- Never read, copy or commit real session logs from the user's computer.
- Use synthetic data in tests and fixtures.
- Do not put API keys, personal paths, user names or email addresses in code, tests, commits or pull requests.

## Checks

Run all of these before you say the work is done:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets
cargo test --workspace
```

On Windows, Rust needs the MSVC toolchain. If the linker `link.exe` is not found, run the build from a Visual Studio x64 developer prompt.
