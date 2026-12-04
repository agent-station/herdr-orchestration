#!/bin/sh
# Puts the horch binary at bin/horch. herdr runs this after `herdr plugin install` ([[build]] in herdr-plugin.toml).
# Downloads the release build for this platform and checks its sha256; builds with cargo when no release fits.
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' herdr-plugin.toml | head -n 1)
case "$(uname -s)-$(uname -m)" in
  Darwin-arm64) target=aarch64-apple-darwin ;;
  Darwin-x86_64) target=x86_64-apple-darwin ;;
  Linux-x86_64) target=x86_64-unknown-linux-musl ;;
  Linux-aarch64 | Linux-arm64) target=aarch64-unknown-linux-musl ;;
  *) target= ;;
esac
url=${HORCH_RELEASE_URL:-https://github.com/agent-station/herdr-orchestration/releases/download/v$version}
sha256() { if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1; }

mkdir -p bin
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
got=
if [ -z "${HORCH_BUILD_FROM_SOURCE:-}" ] && [ -n "$target" ] &&
   curl -fsSL "$url/horch-$target.tar.gz" -o "$tmp/h.tgz" 2>/dev/null &&
   curl -fsSL "$url/horch-$target.tar.gz.sha256" -o "$tmp/h.sha" 2>/dev/null; then
  if [ "$(cut -d' ' -f1 "$tmp/h.sha")" != "$(sha256 "$tmp/h.tgz")" ]; then
    echo "horch: checksum mismatch for horch-$target.tar.gz from $url" >&2
    exit 1
  fi
  tar -xzf "$tmp/h.tgz" -C "$tmp"
  got="release v$version ($target)"
elif command -v cargo >/dev/null; then
  cargo build --release --locked --quiet
  cp target/release/horch "$tmp/horch"
  got="cargo build"
else
  if [ -n "${HORCH_BUILD_FROM_SOURCE:-}" ]; then
    echo "horch: HORCH_BUILD_FROM_SOURCE is set but cargo is not installed" >&2
  else
    echo "horch: no release build for $(uname -s) $(uname -m) at $url, and cargo is not installed" >&2
  fi
  exit 1
fi
mv -f "$tmp/horch" bin/horch
chmod +x bin/horch
bin/horch help >/dev/null

# Agents call `horch`. Link it into ~/.local/bin unless something else already owns that name.
link="$HOME/.local/bin/horch"
if [ ! -e "$link" ] || { [ -L "$link" ] && case "$(readlink "$link")" in */bin/horch) true ;; *) false ;; esac; }; then
  mkdir -p "$HOME/.local/bin"
  ln -sf "$PWD/bin/horch" "$link"
  echo "horch: installed from $got, linked $link"
else
  echo "horch: installed from $got at $PWD/bin/horch ($link exists and was left alone)"
fi
