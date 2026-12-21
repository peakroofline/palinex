# Contributing

Palinex is built for developers who use many coding agents every day. It is also a small project with one maintainer and a clear direction.

Review time is the limit, not ideas or code. It takes more time to review a pull request than to write one with an agent. Read this page before you open an issue or a pull request.

## What we want

- **Bug fixes.** Wrong token counts, wrong costs, a session that does not parse, a crash, a slow scan.
- **Adapter fixes.** An agent changed its log format and Palinex no longer reads it correctly.
- **Bug reports with data.** The agent, its version and a sample log with private data removed.

## What we do not want

We close these pull requests without a full review:

- New features that were not agreed in an issue first.
- Needless redesigns of the UI or of code that works.
- Large changes to the architecture without an issue first. Talk to us before you change how the parts fit together.
- Large refactors and formatting-only changes.
- New dependencies with no clear reason.

If you want one of these, open an issue and explain the problem. A good issue is more useful to us than a large pull request.

## New agent adapters

Support for a new coding agent is welcome, but open an issue first. Include the agent name, where it stores its logs, the log format, and a small sample with private data removed. Wait for agreement before you write the adapter.

## The best way to help

Help us keep the issue list small.

- **Duplicates.** Comment with a link to the original issue or pull request.
- **Fixed bugs.** If an open issue no longer happens on the latest release, say so and give the version.
- **Existing pull requests.** If one already fixes your bug, test it and comment with what you saw. This is better than a second pull request.

## Rules for a pull request

These rules apply to every pull request from outside the project, drafts included. A pull request that follows the rules can still be closed.

### Fix one problem

One pull request fixes one problem. Include every change that the fix needs: code, tests and docs. Put cleanup, refactors and a second fix in separate pull requests.

A small fix for an obvious bug needs no issue. For a larger fix, link the issue that shows the bug.

### Show that it works

Say how you found the bug, how you checked the fix, and what you saw. "Tests pass" is not evidence.

- Add a test that fails before the fix and passes after it.
- For a parser fix, add a small synthetic log as a test fixture.
- For UI changes, add before and after screenshots to the pull request. Do not commit them.

### Keep private data out

Do not commit real session logs, API keys, personal paths, email addresses or private code. Use synthetic data in tests and fixtures. We close a pull request that contains private data, and we ask you to remove it from your fork.

### Code written with agents

You can use coding agents. Palinex was built with them. Point your agent at [AGENTS.md](./AGENTS.md). You are responsible for the result:

- Read every line before you open the pull request.
- Run all the checks on your computer.
- Say which agent and model you used in the pull request description.

A pull request that is clearly unread agent output is closed.

### Pass the checks

All checks must pass before a merge. Run them first:

```bash
cargo fmt --check
cargo clippy --all-targets
cargo test
node --test tests/ui/app.test.mjs
node --test tests/ui/browser.test.mjs   # after cargo build
```

### Do not flood the repo

Do not send many issues or pull requests in a short time. Do not let a bot or an agent open them automatically. A few good pull requests get reviewed. A large number of them gets closed, all together.

### Keep it mergeable

A pull request that conflicts with `main` gets a `needs-rebase` label. If it still conflicts after 14 days with no activity, it is closed.

## When your pull request is closed

A pull request that breaks a rule gets a comment that names the rule. It is closed 7 days later if nothing changes. A reply or a push in that time sends it back for review.

After it is closed, fix the problem and comment on it, or open a new focused pull request that links the old one.

## Security

Report security problems at once with the security issue form. See [SECURITY.md](./SECURITY.md).

## Setup

See [Development and testing](./docs/development.md).
