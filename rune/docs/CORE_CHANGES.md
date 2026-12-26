# Changes to the engine

`crates/palinex-core` is Palinex at `bf46eb1933089dba55dd4ee8d9970df2f9f8171b`. Everything not listed here is unchanged.

| File | Change | Why |
| --- | --- | --- |
| `src/desktop/` | removed | The Tauri window. `app/` replaces it |
| `src/main.rs` → `src/lib.rs` | modules are `pub`; `main` became `run_cli` and `wants_app`; `port_of` is `pub` | Use as a library |
| `src/engine/mod.rs` | `Engine.router`: the routes before the browser guard | Calls inside the process |
| `src/engine/queue.rs` | one `cfg_attr` line removed | The Tauri feature no longer exists |
| `src/inproc.rs` | new | `call`, `call_report` (also says that a newer report exists) and `router_for` |
| `src/sources.rs`, `src/removed_projects.rs` | environments let go of a task before the task is deleted | Upstream bug: "Remove from index" and "Remove data" fail with a foreign key error when a saved environment names a task of the removed sessions |
| `src/cli/init.rs`, `src/cli/mcp.rs` | the program names itself by `$APPIMAGE` if set | An AppImage runs from a temporary folder, so the copied `mcp add` command would stop working |
| `src/benchmarks/harness.rs` | `find_program` finds nothing while `PALINEX_BENCH` is set | A measurement on a real computer must not start its agents. The Tauri port has the same change |
