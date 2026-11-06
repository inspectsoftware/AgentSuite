#!/usr/bin/env bash
# Builds the macOS or Linux installers: dist/Atoma_<version>_<arch>.dmg on macOS,
# dist/atoma_<version>_<arch>.deb and dist/Atoma_<version>_<arch>.AppImage on Linux.
#
# Release-builds atomad, atoma-mcp and the atoma CLI, puts them where the Tauri bundler takes
# them (src-tauri/binaries/, overlay config src-tauri/tauri.bundle.conf.json: the daemon and the
# shim next to the app's binary, the CLI in the app's resources under cli/), then builds the app
# and its bundles. Prints each file's size and SHA-256.
#
# Needs Rust, Node.js (pnpm is fetched with npx when missing) and, on Linux, the WebKitGTK
# development packages (Debian/Ubuntu: libwebkit2gtk-4.1-dev libappindicator3-dev librsvg2-dev
# patchelf). Windows uses scripts/build-installer.ps1 (Inno Setup).
#
#   bash scripts/build-installer.sh
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
app="$root/apps/desktop"
started=$(date +%s)

fail() { printf 'build-installer: %s\nfix: %s\n' "$1" "$2" >&2; exit 1; }

case "$(uname -s)" in
  Darwin) bundles=dmg ;;
  Linux) bundles=deb,appimage ;;
  *) fail "this script builds the macOS and Linux installers" "on Windows run: powershell -ExecutionPolicy Bypass -File scripts\\build-installer.ps1" ;;
esac

# The workspace version; the app must ship with the same one.
version=$(awk '/^\[workspace\.package\]/{p=1;next} /^\[/{p=0} p && /^version *=/{gsub(/[" ]/,"",$0); sub(/^version=/,""); print; exit}' "$root/Cargo.toml")
app_version=$(awk '/^version *=/{gsub(/[" ]/,"",$0); sub(/^version=/,""); print; exit}' "$app/src-tauri/Cargo.toml")
conf_version=$(node -p "require('$app/src-tauri/tauri.conf.json').version")
[ -n "$version" ] || fail "Cargo.toml has no [workspace.package] version" 'add version = "x.y.z" under [workspace.package]'
if [ "$app_version" != "$version" ] || [ "$conf_version" != "$version" ]; then
  fail "versions differ: Cargo.toml $version, apps/desktop/src-tauri/Cargo.toml $app_version, tauri.conf.json $conf_version" "set all three to the same version"
fi
triple=$(rustc -vV | sed -n 's/^host: //p')

echo "Building atomad, atoma-mcp and atoma $version (release, $triple)"
cargo build --release --locked --manifest-path "$root/Cargo.toml" -p atoma-daemon -p atoma-shim -p atoma-cli \
  || fail "the release build failed" "fix the build error above, then run this again"
release="$(cargo metadata --no-deps --format-version 1 --manifest-path "$root/Cargo.toml" | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>console.log(JSON.parse(s).target_directory))')/release"

# Tauri's externalBin wants <name>-<target triple>; the CLI goes in as a plain resource.
bin="$app/src-tauri/binaries"
mkdir -p "$bin/cli"
cp "$release/atomad" "$bin/atomad-$triple"
cp "$release/atoma-mcp" "$bin/atoma-mcp-$triple"
cp "$release/atoma" "$bin/cli/atoma"

echo "Building the desktop app and its bundles ($bundles)"
pnpm=(pnpm)
command -v pnpm >/dev/null 2>&1 || pnpm=(npx --yes pnpm@9)
cd "$app"
"${pnpm[@]}" install --frozen-lockfile || fail "pnpm install failed" "check your network connection, then run this again"
"${pnpm[@]}" tauri build --config src-tauri/tauri.bundle.conf.json --bundles "$bundles" -- --locked \
  || fail "the app build failed" "fix the build error above, then run this again"

app_release="$(cargo metadata --no-deps --format-version 1 --manifest-path "$app/src-tauri/Cargo.toml" | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>console.log(JSON.parse(s).target_directory))')/release"
mkdir -p "$root/dist"
found=0
for f in "$app_release"/bundle/dmg/*.dmg "$app_release"/bundle/deb/*.deb "$app_release"/bundle/appimage/*.AppImage; do
  [ -f "$f" ] || continue
  cp "$f" "$root/dist/"
  out="$root/dist/$(basename "$f")"
  size=$(du -k "$out" | cut -f1)
  sum=$( (command -v sha256sum >/dev/null && sha256sum "$out" || shasum -a 256 "$out") | cut -d' ' -f1)
  printf '\nInstaller: %s\nSize:      %s KB\nSHA-256:   %s\n' "$out" "$size" "$sum"
  found=1
done
[ "$found" = 1 ] || fail "the bundler wrote no installer under $app_release/bundle" "read the tauri build output above"
printf 'Built in   %s s\n' "$(( $(date +%s) - started ))"
