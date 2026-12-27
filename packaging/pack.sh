#!/usr/bin/env bash
# Builds Palinex and packs it for this system (Linux or macOS).
#   packaging/pack.sh --out dist                       the release for users
#   packaging/pack.sh --out dist --dev                 a quick test of the script
#   packaging/pack.sh --out dist --bin path/to/palinex --version 0.4.0
# Run it again with a newer version and the same --out: the folder then also
# holds the delta from the release before. The folder is the update feed.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
tools=${PALINEX_TOOLS:-${XDG_CACHE_HOME:-$HOME/.cache}/palinex-tools}
out= bin= profile=release-lean
version=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' "$root/Cargo.toml")
while [ $# -gt 0 ]; do
  case $1 in
    --out) out=$2; shift 2 ;;
    --bin) bin=$2; shift 2 ;;
    --version) version=$2; shift 2 ;;
    --dev) profile=dev; shift ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
done
[ -n "$out" ] || { echo "say where to: --out <folder>" >&2; exit 2; }

if [ -z "$bin" ]; then
  (cd "$root" && cargo build --locked -p palinex --profile "$profile")
  folder=$profile; [ "$profile" = dev ] && folder=debug
  bin=${CARGO_TARGET_DIR:-$root/target}/$folder/palinex
fi

export DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1 TERM=dumb
command -v dotnet >/dev/null || { echo "install the .NET SDK 8 first, for example: apt-get install --no-install-recommends dotnet-sdk-8.0 squashfs-tools zstd" >&2; exit 1; }
[ "$(uname)" = Darwin ] || { command -v mksquashfs && command -v zstd; } >/dev/null || { echo "install squashfs-tools and zstd first" >&2; exit 1; }
[ -x "$tools/vpk" ] || dotnet tool install vpk --version 1.2.161 --tool-path "$tools"

work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
mkdir -p "$work/app" "$out"
cp "$bin" "$work/app/palinex"; chmod +x "$work/app/palinex"
cp "$root/LICENSE" "$root/NOTICE" "$work/app/"

# Never "palinex": on Windows the installer empties the folder %LocalAppData%\<packId>,
# and %LocalAppData%\palinex holds the user's database.
options=(--packId PalinexApp --packTitle Palinex --packAuthors Palinex --packVersion "$version" --packDir "$work/app" --mainExe palinex --outputDir "$out")
if [ "$(uname)" = Darwin ]; then
  mkdir "$work/icon.iconset"
  for side in 16 32 128 256; do
    sips -z $side $side "$root/packaging/icon.png" --out "$work/icon.iconset/icon_${side}x$side.png" >/dev/null
  done
  iconutil -c icns "$work/icon.iconset" -o "$work/icon.icns"
  # Set both names to sign and notarize; without them macOS warns users.
  [ -n "${PALINEX_SIGN_APP:-}" ] && options+=(--signAppIdentity "$PALINEX_SIGN_APP")
  [ -n "${PALINEX_NOTARY:-}" ] && options+=(--notaryProfile "$PALINEX_NOTARY")
  "$tools/vpk" pack "${options[@]}" --bundleId dev.palinex.app --icon "$work/icon.icns"
else
  "$tools/vpk" pack "${options[@]}" --categories "Development;" --icon "$root/packaging/icon.png"
fi
ls -l "$out"
