# Development and testing

Requires Rust.

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets
cargo test --workspace                  # unit tests and end-to-end tests
```

- `rust-toolchain.toml` selects the version of Rust.
- `app/src/**` and `crates/*/src/**` have the unit tests next to the code they check.
- `app/tests/end_to_end.rs` creates a home folder with logs from six agents, scans it twice and checks tokens, cost and the API of the pages. It uses `palinex test-engine`, which only debug builds have.

GitHub runs all checks on Linux for every pull request. Windows and macOS run the tests. Python and Docker are only needed for executable benchmark modes.

## Installers and updates

[Velopack](https://velopack.io) makes the installers. You need the .NET SDK 8 or later.

- Windows: `packaging\pack.ps1 -Out dist`
- macOS and Linux: `bash packaging/pack.sh --out dist`

To release, change `version` in `Cargo.toml`, merge, and push the tag `v<version>`. The release workflow builds the three systems and publishes the files. Installed copies read `releases.<system>.json` from the GitHub release.

To test an update, set `PALINEX_UPDATE_URL` to a folder with a newer version. `packaging/prove-update.sh` does this on Linux.

[Benchmark hooks](./bench-hooks.md) lists the variables that measure the app.
