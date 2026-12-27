#!/usr/bin/env bash
# Proves the update on Linux, from a local folder as the feed, with a real click:
# version 1 -> 2 (full package) -> 3 (delta only).
#   packaging/prove-update.sh                     builds the release
#   packaging/prove-update.sh --bin <palinex>     uses this program
#   packaging/prove-update.sh --bin <v1> --bin <v2> --bin <v3>
# A Linux AppImage does not carry its own package, so the first update of an
# installation loads the full package. Every later one can load a delta. To be
# sure of that, the full package of version 3 is taken away before the update.
# Needs xvfb, xdotool and python3. Your own data is not touched.
set -Eeuo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
bins=()
while [ $# -gt 0 ]; do
  case $1 in --bin) bins+=("$(realpath "$2")"); shift 2 ;; *) echo "unknown option $1" >&2; exit 2 ;; esac
done
for need in Xvfb xdotool python3; do command -v $need >/dev/null || { echo "install $need first" >&2; exit 1; }; done
if [ ${#bins[@]} = 0 ]; then
  (cd "$root" && cargo build --locked -p palinex --profile release-lean)
  bins=("${CARGO_TARGET_DIR:-$root/target}/release-lean/palinex")
fi

packages=/var/tmp/velopack/PalinexApp
[ -e "$packages" ] && { echo "$packages exists: Palinex is installed here. Move it away first." >&2; exit 1; }
work=$(mktemp -d); feed=$work/feed; app=$work/palinex.AppImage
xvfb= ; pid=
# Programs that have our own bench file in their environment are ours.
ours() { grep -lsz "^PALINEX_BENCH=$work/" /proc/[0-9]*/environ 2>/dev/null | cut -d/ -f3 || true; }
finish() {
  for p in $(ours); do kill "$p" 2>/dev/null || true; done
  [ -n "$xvfb" ] && kill "$xvfb" 2>/dev/null || true
  rm -rf "$work" "$packages"
}
trap finish EXIT
trap '' PIPE   # an app that ended must give a message, not end this script
trap 'echo "FAIL: line $LINENO"' ERR
fail() { echo "FAIL: $*"; tail -n 20 "$work"/out.* 2>/dev/null || true; exit 1; }

for n in 1 2 3; do
  # Two builds of one source are the same file, so mark each version.
  if [ ${#bins[@]} -ge 3 ]; then cp "${bins[$((n - 1))]}" "$work/palinex"; else cp "${bins[0]}" "$work/palinex"; printf 'version %s' $n >> "$work/palinex"; fi
  "$root/packaging/pack.sh" --bin "$work/palinex" --version $n.0.0 --out "$work/all" > "$work/pack.$n" || { cat "$work/pack.$n"; fail "pack $n"; }
  cp "$work/all/PalinexApp.AppImage" "$work/$n.AppImage"
done
size() { stat -c %s "$1" | numfmt --to=iec --format=%.1f; }
echo "program        $(size "$work/palinex")"
echo "AppImage       $(size "$work/3.AppImage")"
echo "full package   $(size "$work/all/PalinexApp-3.0.0-linux-full.nupkg")"
echo "delta 1 -> 2   $(size "$work/all/PalinexApp-2.0.0-linux-delta.nupkg")"
echo "delta 2 -> 3   $(size "$work/all/PalinexApp-3.0.0-linux-delta.nupkg")"

display=:$((90 + RANDOM % 400))
# Without -noreset the screen starts anew when its last program ends, and the next one cannot connect.
Xvfb $display -screen 0 1280x820x24 -nolisten tcp -noreset 2>/dev/null & xvfb=$!
for _ in $(seq 100); do DISPLAY=$display xdotool getdisplaygeometry >/dev/null 2>&1 && break; sleep 0.1; done
DISPLAY=$display xdotool getdisplaygeometry >/dev/null || fail "the virtual screen did not start"
mkdir -p "$work/home" "$work/run" "$feed"
export HOME=$work/home XDG_RUNTIME_DIR=$work/run DISPLAY=$display APPIMAGE_EXTRACT_AND_RUN=1
export PALINEX_DB_PATH=$work/home/palinex.db PALINEX_UPDATE_URL=$feed PALINEX_BENCH_STEPS=-
unset XDG_CONFIG_HOME XDG_DATA_HOME XDG_CACHE_HOME

version() { (cd "$work" && rm -rf squashfs-root && "$app" --appimage-extract usr/bin/sq.version >/dev/null && sed -n 's/.*<version>\(.*\)<.*/\1/p' squashfs-root/usr/bin/sq.version); }
publish() { cp "$work/all/PalinexApp-$1.0.0-linux-"*.nupkg "$feed/"; python3 - "$work/all/releases.linux.json" "$feed/releases.linux.json" "$1" <<'P'
import json, sys
all, out, top = sys.argv[1:]
feed = json.load(open(all))
feed["Assets"] = [a for a in feed["Assets"] if int(a["Version"].split(".")[0]) <= int(top)]
json.dump(feed, open(out, "w"))
P
}
# Print the middle of the element $1 of the bench file $2, once it stands still.
place() { python3 - "$1" "$2" <<'P'
import json, sys
try: lines = [json.loads(l) for l in open(sys.argv[2])]
except OSError: lines = []
r = [l for l in lines if l.get("of") == sys.argv[1] and "x" in l]
if len(r) > 2: print(int(r[-1]["x"] + r[-1]["w"] / 2), int(r[-1]["y"] + r[-1]["h"] / 2))
P
}
# Start version $1, wait for the question about version $2, click "Update now", and see version $2 run.
update() {
  local from=$1 to=$2 bench=$work/bench.$2 out=$work/out.$2
  rm -f "$work/steps"; mkfifo "$work/steps"
  PALINEX_BENCH=$bench "$app" --no-scan < "$work/steps" > "$out" 2>&1 &
  exec 7> "$work/steps"
  local at=
  for _ in $(seq 120); do
    sleep 0.5
    echo '{"do":"rect","of":"update-now"}' >&7 2>/dev/null || { wait $! || echo "exit code $?"; fail "version $from ended by itself"; }
    at=$(place update-now "$bench")
    [ -n "$at" ] && break
  done
  [ -n "$at" ] || fail "version $from did not offer version $to"
  [ "$(version)" = "$from.0.0" ] || fail "version $from changed without a click"
  local old; old=$(ours | sort)
  xdotool mousemove $at click 1
  exec 7>&-
  for _ in $(seq 120); do
    sleep 0.5
    # The new one started: a second "engine_ready" in the same file.
    [ "$(grep -c '"mark":"engine_ready"' "$bench")" -ge 2 ] && break
  done
  [ "$(grep -c '"mark":"engine_ready"' "$bench")" -ge 2 ] || fail "version $to did not start"
  [ "$(version)" = "$to.0.0" ] || fail "expected version $to, found $(version)"
  for p in $old; do [ -e "/proc/$p" ] && [ "$(tr -d '\0' < /proc/$p/comm)" = palinex ] && fail "version $from still runs"; done
  for p in $(ours); do kill "$p" 2>/dev/null || true; done
  sleep 1
}

cp "$work/1.AppImage" "$app"
publish 2
update 1 2; echo "ok: 1 -> 2 after a click"
publish 3
rm "$feed/PalinexApp-3.0.0-linux-full.nupkg"
update 2 3; echo "ok: 2 -> 3 after a click, from the delta alone"
cmp -s "$app" "$work/3.AppImage" && echo "ok: the result is byte for byte the AppImage of version 3"
echo PASS
