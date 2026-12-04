#!/bin/sh
# Run inside a fresh Debian or Rust Bookworm container.
set -eu

apt-get update -qq
DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends ca-certificates curl git

arch=$(uname -m)
curl -fsSLo /usr/local/bin/herdr "https://github.com/herdrdev/herdr/releases/download/v0.9.5/herdr-linux-$arch"
chmod +x /usr/local/bin/herdr
herdr --version
export PATH="$HOME/.local/bin:$PATH"

if [ "${HORCH_BUILD_FROM_SOURCE:-}" = 1 ]; then
    cargo --version
elif command -v cargo >/dev/null; then
    echo "Use an image without Cargo for the release check." >&2
    exit 1
fi

herdr plugin install agent-station/herdr-orchestration --yes
herdr plugin list
horch help
horch_path=$(readlink -f "$(command -v horch)")
checkout=$(dirname "$(dirname "$horch_path")")
git -C "$checkout" rev-parse HEAD

if [ "${HORCH_BUILD_FROM_SOURCE:-}" = 1 ]; then
    cmp "$horch_path" "$checkout/target/release/horch"
    echo "Installed binary matches the Cargo build on $arch."
else
    version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$checkout/herdr-plugin.toml" | head -n 1)
    asset="horch-$arch-unknown-linux-musl.tar.gz"
    url="https://github.com/agent-station/herdr-orchestration/releases/download/v$version"
    assets=$(mktemp -d)
    cd "$assets"
    curl -fsSLO "$url/$asset"
    curl -fsSLO "$url/$asset.sha256"
    sha256sum -c "$asset.sha256"
    tar -xzf "$asset"
    cmp "$horch_path" horch
    echo "Installed binary matches the published musl asset on $arch."

    printf '%064d  %s\n' 0 "$asset" > "$asset.sha256"
    mkdir bad-home
    if HOME="$assets/bad-home" HORCH_RELEASE_URL="file://$assets" \
        herdr plugin install agent-station/herdr-orchestration --yes > mismatch.log 2>&1; then
        echo "Install unexpectedly accepted an invalid checksum." >&2
        exit 1
    fi
    grep -F "checksum mismatch for $asset" mismatch.log
    test ! -L "$assets/bad-home/.local/bin/horch"
fi

HORCH_STATE=/tmp/linux-horch HERDR_PLUGIN_EVENT_JSON='{"data":{"pane_id":"w1:p1","agent_status":"idle"}}' horch _hook
echo "Hook invocation passed on $arch."
