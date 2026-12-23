# Configuration

Palinex works out of the box with zero configuration. To enable or disable adapters or override discovery paths, copy [`config.example.toml`](../config.example.toml) to `config.toml` in your OS configuration directory:

- **Windows:** `%APPDATA%\palinex\palinex\config\config.toml`
- **macOS:** `~/Library/Application Support/dev.palinex.palinex/config.toml`
- **Linux:** `~/.config/palinex/config.toml`

Paths in `config.toml` support `~` home-directory expansion. See [`.env.example`](../.env.example) and `config.example.toml` for environment variables and source options.

## WSL

On Windows, Palinex reads the agents on Windows and the agents in WSL. You do not have to install Palinex in WSL.

- A scan reads each WSL system that runs. It reads the default folders of each agent in each home folder.
- A scan does not start a stopped system. To start it and read it, select **Start and read** in Settings, or run `palinex scan --wsl`.
- While Palinex is open, it reads WSL at the start, every 30 minutes, and when you select **Rescan**. It shows new messages of agents on Windows sooner, because Windows reports no changes in WSL files.
- Palinex keeps the history of a system that is stopped.
- Palinex only reads the files. It copies an agent database to a temporary folder before it opens it, because SQLite is not reliable over the WSL file share.
- If you set `paths` for an agent, they replace the default folders on Windows only. Palinex still reads the default folders in WSL.

To turn this off:

```toml
[wsl]
enabled = false
```
