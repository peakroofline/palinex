# Palinex on Rune, with glass

This folder is a native version of the Palinex app. It uses [Rune](https://github.com/anomalyco/rune) and not a web page.
It starts from Palinex 0.3.1, commit `bf46eb1`. It does not change the files outside this folder.

Glass panels are on by default. To turn them off, open **Settings** and use the **Glass** switch.

## Build

You need Rust 1.99.1. `rust-toolchain.toml` selects it. On Windows, you also need the MSVC build tools.

```bash
cd rune
cargo build --release --locked -p palinex
```

The program is `target/release/palinex`, or `target\release\palinex.exe` on Windows.

It opens the same database as the original app. Quit the original app first.

## Test

```bash
cargo test --workspace --locked
```

## Make an installer

The installers use [Velopack](https://velopack.io). You need the .NET SDK 8.

- Windows: `packaging\pack.ps1 -Out dist`
- Linux and macOS: `bash packaging/pack.sh --out dist`

The installers are not signed. To sign on Windows, use `-Sign`.

## Folders

| Folder | Contents |
| --- | --- |
| `app/` | Window, sidebar, search, tray, updates |
| `crates/palinex-core/` | The Palinex engine. `docs/CORE_CHANGES.md` lists each change |
| `crates/px-ui/` | Theme, glass, motion, charts |
| `crates/px-*/` | One crate for each page |
| `packaging/` | Installers and updates |

## Known limits

- Scrolling with glass uses most of a built-in graphics chip. On an Intel UHD it ran at 38 frames per second.
- The date picker in Work and the "Semantic analysis" section in Settings are missing.
