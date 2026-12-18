#!/usr/bin/env python3
"""Minimal remote sandbox API for Palinex's RemoteSandboxApiBackend.

Uses only the Python standard library plus the local Docker CLI. Each sandbox
is an ephemeral container with a bind-mounted temporary workspace. The default
container network mode is `none`; set SANDBOX_ALLOW_NETWORK=1 to opt out.

Endpoints:
  POST   /v1/sandboxes
  POST   /v1/sandboxes/{id}/apply-patch
  POST   /v1/sandboxes/{id}/exec
  DELETE /v1/sandboxes/{id}
  GET    /healthz
"""

from __future__ import annotations

import atexit
import base64
import json
import os
import shutil
import subprocess
import tempfile
import threading
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlparse

HOST = os.environ.get("SANDBOX_HOST", "127.0.0.1")
PORT = int(os.environ.get("SANDBOX_PORT", "8787"))
TOKEN = os.environ.get("SANDBOX_TOKEN", "").strip()
DEFAULT_IMAGE = os.environ.get("SANDBOX_IMAGE", "python:3.12-slim").strip()
ALLOW_NETWORK = os.environ.get("SANDBOX_ALLOW_NETWORK", "").strip() in {"1", "true", "yes"}
PREVIEW_BASE = os.environ.get("SANDBOX_PREVIEW_BASE_URL", "").strip().rstrip("/")
MAX_BODY_BYTES = 64 * 1024 * 1024
MAX_OUTPUT_CHARS = 8000

_sandboxes: dict[str, dict] = {}
_lock = threading.Lock()


def tail(text: str, limit: int = MAX_OUTPUT_CHARS) -> str:
    if len(text) <= limit:
        return text
    return text[-limit:]


def run_cmd(argv: list[str], timeout: float | None = None) -> subprocess.CompletedProcess:
    return subprocess.run(
        argv,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
        check=False,
    )


def cleanup_sandbox(sandbox_id: str) -> bool:
    with _lock:
        record = _sandboxes.pop(sandbox_id, None)
    if not record:
        return False
    container_id = record.get("container_id")
    if container_id:
        try:
            run_cmd(["docker", "rm", "-f", container_id], timeout=30)
        except Exception:
            pass
    workdir = record.get("workdir")
    if workdir:
        shutil.rmtree(workdir, ignore_errors=True)
    return True


def cleanup_all() -> None:
    with _lock:
        ids = list(_sandboxes.keys())
    for sandbox_id in ids:
        cleanup_sandbox(sandbox_id)


atexit.register(cleanup_all)


def exec_in_container(container_id: str, command: str, timeout: float) -> dict:
    started = time.monotonic()
    proc = subprocess.Popen(
        ["docker", "exec", "-w", "/sandbox/repo", container_id, "sh", "-c", command],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    timed_out = False
    stdout = ""
    stderr = ""
    try:
        stdout, stderr = proc.communicate(timeout=timeout)
    except subprocess.TimeoutExpired:
        timed_out = True
        proc.kill()
        try:
            stdout, stderr = proc.communicate(timeout=5)
        except Exception:
            stdout, stderr = "", ""
    duration_ms = int((time.monotonic() - started) * 1000)
    return {
        "exit_code": None if timed_out else proc.returncode,
        "timed_out": timed_out,
        "duration_ms": duration_ms,
        "stdout_tail": tail(stdout or ""),
        "stderr_tail": tail(stderr or ""),
    }


def preview_url_for(sandbox_id: str) -> str | None:
    if not PREVIEW_BASE:
        return None
    return f"{PREVIEW_BASE}/{sandbox_id}"


def create_sandbox(payload: dict) -> tuple[int, dict]:
    base_commit = str(payload.get("base_commit", "")).strip()
    bundle_b64 = payload.get("repo_bundle_b64")
    image = str(payload.get("image") or DEFAULT_IMAGE).strip()
    if not base_commit or not all(c in "0123456789abcdefABCDEF" for c in base_commit):
        return 400, {"error": "base_commit must be a hex commit SHA"}
    if not isinstance(bundle_b64, str) or not bundle_b64.strip():
        return 400, {"error": "repo_bundle_b64 is required"}
    if not image:
        return 400, {"error": "image must not be empty"}
    try:
        bundle = base64.b64decode(bundle_b64, validate=True)
    except Exception:
        return 400, {"error": "repo_bundle_b64 is not valid base64"}
    if not bundle:
        return 400, {"error": "repo_bundle_b64 decoded to an empty bundle"}

    sandbox_id = "sbx-" + uuid.uuid4().hex[:16]
    workdir = tempfile.mkdtemp(prefix="palinex-sandbox-")
    bundle_path = os.path.join(workdir, "repo.bundle")
    try:
        with open(bundle_path, "wb") as fh:
            fh.write(bundle)
        os.chmod(workdir, 0o755)
        os.chmod(bundle_path, 0o644)
        run_args = [
            "docker",
            "run",
            "-d",
            "--rm",
            "--cpus=2",
            "--memory=2g",
            "-v",
            f"{workdir}:/sandbox",
            "-w",
            "/sandbox",
            image,
            "sleep",
            "infinity",
        ]
        if not ALLOW_NETWORK:
            run_args[3:3] = ["--network=none"]
        started = run_cmd(run_args, timeout=120)
        if started.returncode != 0:
            return 502, {
                "error": "docker run failed: " + tail((started.stderr or started.stdout).strip(), 500)
            }
        container_id = started.stdout.strip().splitlines()[-1].strip()
        init_cmd = (
            "rm -rf /sandbox/repo && "
            f"if git clone -q /sandbox/repo.bundle /sandbox/repo 2>/dev/null && "
            f"git -C /sandbox/repo checkout -q --detach {base_commit}; then "
            "true; "
            "else "
            "rm -rf /sandbox/repo && mkdir -p /sandbox/repo && "
            "git -C /sandbox/repo init -q && "
            "git -C /sandbox/repo fetch -q /sandbox/repo.bundle '+refs/*:refs/*' && "
            f"git -C /sandbox/repo checkout -q --detach {base_commit}; "
            "fi"
        )
        init = run_cmd(["docker", "exec", container_id, "sh", "-c", init_cmd], timeout=120)
        if init.returncode != 0:
            try:
                run_cmd(["docker", "rm", "-f", container_id], timeout=30)
            except Exception:
                pass
            shutil.rmtree(workdir, ignore_errors=True)
            return 400, {
                "error": "failed to unpack bundle or checkout base_commit: "
                + tail((init.stderr or init.stdout).strip(), 500)
            }
        record = {
            "sandbox_id": sandbox_id,
            "container_id": container_id,
            "workdir": workdir,
            "image": image,
            "base_commit": base_commit,
            "created_at": time.time(),
        }
        with _lock:
            _sandboxes[sandbox_id] = record
        response = {"sandbox_id": sandbox_id, "image": image, "base_commit": base_commit}
        preview = preview_url_for(sandbox_id)
        if preview:
            response["preview_url"] = preview
        return 200, response
    except subprocess.TimeoutExpired:
        shutil.rmtree(workdir, ignore_errors=True)
        return 504, {"error": "sandbox container startup timed out"}
    except Exception as exc:
        shutil.rmtree(workdir, ignore_errors=True)
        return 500, {"error": f"sandbox create failed: {exc}"}


def get_sandbox(sandbox_id: str) -> dict | None:
    with _lock:
        return _sandboxes.get(sandbox_id)


def apply_patch(sandbox_id: str, payload: dict) -> tuple[int, dict]:
    record = get_sandbox(sandbox_id)
    if not record:
        return 404, {"error": "sandbox not found"}
    patch = payload.get("patch")
    label = str(payload.get("label") or "patch")
    if not isinstance(patch, str) or not patch.strip():
        return 200, {"applied": False, "error": "patch must not be empty", "label": label}
    patch_name = f"patch-{uuid.uuid4().hex}.diff"
    patch_path = os.path.join(record["workdir"], patch_name)
    try:
        with open(patch_path, "w", encoding="utf-8", newline="") as fh:
            fh.write(patch)
        os.chmod(patch_path, 0o644)
        result = run_cmd(
            [
                "docker",
                "exec",
                "-w",
                "/sandbox/repo",
                record["container_id"],
                "git",
                "apply",
                "--whitespace=nowarn",
                f"/sandbox/{patch_name}",
            ],
            timeout=60,
        )
        if result.returncode == 0:
            return 200, {"applied": True, "label": label}
        detail = (result.stderr or result.stdout or "git apply failed").strip()
        return 200, {"applied": False, "error": tail(detail, 500), "label": label}
    except subprocess.TimeoutExpired:
        return 200, {"applied": False, "error": "git apply timed out", "label": label}
    except Exception as exc:
        return 200, {"applied": False, "error": f"apply-patch failed: {exc}", "label": label}
    finally:
        try:
            os.remove(patch_path)
        except OSError:
            pass


def exec_command(sandbox_id: str, payload: dict) -> tuple[int, dict]:
    record = get_sandbox(sandbox_id)
    if not record:
        return 404, {"error": "sandbox not found"}
    command = payload.get("cmd")
    if not isinstance(command, str) or not command.strip():
        return 400, {"error": "cmd must not be empty"}
    raw_timeout = payload.get("timeout_secs", 60)
    try:
        timeout = float(raw_timeout)
    except (TypeError, ValueError):
        timeout = 60.0
    timeout = max(1.0, min(timeout, 300.0))
    try:
        result = exec_in_container(record["container_id"], command, timeout)
    except Exception as exc:
        return 500, {"error": f"sandbox exec failed: {exc}"}
    preview = preview_url_for(sandbox_id)
    if preview:
        result["preview_url"] = preview
    return 200, result


def delete_sandbox(sandbox_id: str) -> tuple[int, dict]:
    if not cleanup_sandbox(sandbox_id):
        return 404, {"error": "sandbox not found"}
    return 200, {"deleted": True, "sandbox_id": sandbox_id}


class Handler(BaseHTTPRequestHandler):
    server_version = "PalinexSandbox/0.1"

    def log_message(self, fmt: str, *args) -> None:  # quieter logs
        if os.environ.get("SANDBOX_VERBOSE", "").strip() in {"1", "true", "yes"}:
            super().log_message(fmt, *args)

    def _authorized(self) -> bool:
        if not TOKEN:
            return True
        auth = self.headers.get("Authorization", "")
        api_key = self.headers.get("x-api-key", "")
        return auth == f"Bearer {TOKEN}" or api_key == TOKEN

    def _send(self, status: int, payload: dict) -> None:
        body = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        try:
            self.wfile.write(body)
        except BrokenPipeError:
            pass

    def _read_json(self) -> tuple[dict | None, str | None]:
        try:
            length = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            return None, "invalid Content-Length"
        if length < 0 or length > MAX_BODY_BYTES:
            return None, "request body too large"
        raw = self.rfile.read(length) if length else b""
        if not raw.strip():
            return {}, None
        try:
            value = json.loads(raw.decode("utf-8"))
        except Exception as exc:
            return None, f"invalid JSON body: {exc}"
        if not isinstance(value, dict):
            return None, "JSON body must be an object"
        return value, None

    def _path_parts(self) -> list[str]:
        return [p for p in urlparse(self.path).path.split("/") if p]

    def do_GET(self) -> None:  # noqa: N802
        if urlparse(self.path).path == "/healthz":
            self._send(200, {"ok": True, "sandboxes": len(_sandboxes)})
            return
        self._send(404, {"error": "not found"})

    def do_POST(self) -> None:  # noqa: N802
        if not self._authorized():
            self._send(401, {"error": "unauthorized"})
            return
        parts = self._path_parts()
        payload, err = self._read_json()
        if err:
            self._send(400, {"error": err})
            return
        assert payload is not None
        if parts == ["v1", "sandboxes"]:
            status, response = create_sandbox(payload)
            self._send(status, response)
            return
        if len(parts) == 4 and parts[0] == "v1" and parts[1] == "sandboxes":
            sandbox_id, action = parts[2], parts[3]
            if action == "apply-patch":
                status, response = apply_patch(sandbox_id, payload)
                self._send(status, response)
                return
            if action == "exec":
                status, response = exec_command(sandbox_id, payload)
                self._send(status, response)
                return
        self._send(404, {"error": "not found"})

    def do_DELETE(self) -> None:  # noqa: N802
        if not self._authorized():
            self._send(401, {"error": "unauthorized"})
            return
        parts = self._path_parts()
        if len(parts) == 3 and parts[0] == "v1" and parts[1] == "sandboxes":
            status, response = delete_sandbox(parts[2])
            self._send(status, response)
            return
        self._send(404, {"error": "not found"})


def main() -> None:
    if shutil.which("docker") is None:
        raise SystemExit("sandbox-server requires the docker CLI on PATH")
    server = ThreadingHTTPServer((HOST, PORT), Handler)
    print(f"Palinex sandbox server listening on http://{HOST}:{PORT}", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
        cleanup_all()


if __name__ == "__main__":
    main()
