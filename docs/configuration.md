# Configuration

Palinex works out of the box with zero configuration. To enable or disable adapters or override discovery paths, copy [`config.example.toml`](../config.example.toml) to `config.toml` in your OS configuration directory:

- **Windows:** `%APPDATA%\palinex\palinex\config\config.toml`
- **macOS:** `~/Library/Application Support/dev.palinex.palinex/config.toml`
- **Linux:** `~/.config/palinex/config.toml`

Paths in `config.toml` support `~` home-directory expansion. See [`.env.example`](../.env.example) and `config.example.toml` for environment variables and source options.
