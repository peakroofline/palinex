# Palinex sandbox-server

Optional companion server for Palinex's `RemoteSandboxApiBackend`. Palinex
itself stays a single native Rust binary. This server implements the four
endpoints Palinex calls when `PALINEX_EXECUTION_BACKEND=remote_sandbox_api` is
set.

## Requirements

- Python 3.10+ (standard library only)
- Docker CLI with access to a Docker daemon
- A sandbox image that contains `git` and the task runtime. Palinex sends
  `python:3.12-slim` by default; override it with `PALINEX_SANDBOX_IMAGE` or
  build a project-specific image. The image must include `git` because the
  server clones the repo bundle inside the container.

## Run

```sh
SANDBOX_TOKEN=change-me python sandbox-server/server.py
```

Then start Palinex with:

```sh
PALINEX_EXECUTION_BACKEND=remote_sandbox_api
PALINEX_SANDBOX_URL=http://127.0.0.1:8787
PALINEX_SANDBOX_TOKEN=change-me
PALINEX_SANDBOX_IMAGE=your-image-with-git-and-runtime
```

## Environment

| Variable | Default | Purpose |
| --- | --- | --- |
| `SANDBOX_HOST` | `127.0.0.1` | Bind address |
| `SANDBOX_PORT` | `8787` | Bind port |
| `SANDBOX_TOKEN` | empty | Require `Authorization: Bearer <token>` or `x-api-key` |
| `SANDBOX_IMAGE` | `python:3.12-slim` | Fallback image when the request omits `image` |
| `SANDBOX_ALLOW_NETWORK` | unset | Set to `1` to omit Docker `--network=none` |
| `SANDBOX_PREVIEW_BASE_URL` | empty | Optional base URL; responses include `<base>/<sandbox_id>` |
| `SANDBOX_VERBOSE` | unset | Set to `1` to log HTTP requests |

## API contract

### `POST /v1/sandboxes`

Request:

```json
{
  "base_commit": "<full git SHA>",
  "repo_bundle_b64": "<base64 git bundle>",
  "image": "python:3.12-slim",
  "verify_cmd": "python -m unittest"
}
```

Creates a temporary workspace, decodes the bundle, starts an ephemeral Docker
container (`--rm --network=none --cpus=2 --memory=2g` by default) with the
workspace mounted at `/sandbox`, then clones the bundle to `/sandbox/repo` and
checks out `base_commit`.

Response: `{"sandbox_id": "sbx-...", "image": "...", "base_commit": "...",
"preview_url": "..."}`. `preview_url` is present only when
`SANDBOX_PREVIEW_BASE_URL` is configured.

### `POST /v1/sandboxes/{id}/apply-patch`

Request: `{"patch": "diff --git ...", "label": "test|candidate"}`.

Runs `git apply --whitespace=nowarn` inside the container.

Response: `{"applied": true}` on success, or `{"applied": false, "error": "..."}`
when the patch does not apply.

### `POST /v1/sandboxes/{id}/exec`

Request: `{"cmd": "...", "timeout_secs": 60}`.

Runs `sh -c <cmd>` in `/sandbox/repo` inside the container.

Response:

```json
{
  "exit_code": 0,
  "timed_out": false,
  "duration_ms": 42,
  "stdout_tail": "...",
  "stderr_tail": "...",
  "preview_url": "..."
}
```

`exit_code` is `null` when the command times out. Output is truncated to the
last 8000 characters.

### `DELETE /v1/sandboxes/{id}`

Force-removes the container and deletes the temporary workspace. Palinex calls
this on every completion and error path.

Response: `{"deleted": true, "sandbox_id": "sbx-..."}`.

## Docker image for the server itself

```sh
docker build -t palinex-sandbox-server sandbox-server
docker run --rm -p 8787:8787 \
  -v /var/run/docker.sock:/var/run/docker.sock \
  -e SANDBOX_TOKEN=change-me \
  palinex-sandbox-server
```

Mounting the Docker socket gives the server control of the host daemon. Run it
only on a trusted host or network boundary. Sandbox containers get no network
by default and are deleted on `DELETE` or when the server exits.
