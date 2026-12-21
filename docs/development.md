# Development and testing

Requires Rust 1.85+ and Node 22 or later for the UI tests.

```bash
cargo fmt --check
cargo clippy --all-targets
cargo test                              # unit tests and end-to-end tests
node --test tests/ui/app.test.mjs       # dashboard logic
node --test tests/ui/browser.test.mjs   # dashboard in Chrome, after `cargo build`
```

- `src/**` has the unit tests next to the code they check.
- `tests/end_to_end.rs` creates a home folder with logs from six agents, scans it twice and checks tokens, cost and the dashboard API.
- `tests/ui/` checks the dashboard and needs no extra packages.

GitHub runs all checks on Linux for every pull request and all but the browser test on Windows. Python and Docker are only needed for executable benchmark modes.
