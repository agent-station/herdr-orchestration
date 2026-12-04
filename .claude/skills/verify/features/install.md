# Install as a herdr plugin

`herdr plugin install agent-station/herdr-orchestration` runs `scripts/install.sh` ([[build]] in herdr-plugin.toml), which places `bin/horch`.

## Sub-features

- release download for the platform with sha256 check (`HORCH_RELEASE_URL` overrides the base URL)
- checksum mismatch refused, nothing installed
- cargo fallback; `HORCH_BUILD_FROM_SOURCE=1` forces it
- clear error when neither works
- `~/.local/bin/horch` linked unless that name belongs to something else; reinstall refreshes its own link

## How to get to it (user POV)

`herdr plugin install agent-station/herdr-orchestration`, or from a checkout `sh scripts/install.sh`.

## Driving it with the install script

Use a throwaway HOME so the user's link is untouched, and keep the toolchain reachable:
```sh
S=$(mktemp -d); T=aarch64-apple-darwin   # match uname: x86_64-apple-darwin, x86_64-unknown-linux-musl, aarch64-unknown-linux-musl
mkdir -p $S/rel $S/home
tar -czf $S/rel/horch-$T.tar.gz -C target/release horch
(cd $S/rel && shasum -a 256 horch-$T.tar.gz > horch-$T.tar.gz.sha256)
env HOME=$S/home PATH=/usr/bin:/bin HORCH_RELEASE_URL=file://$S/rel sh scripts/install.sh
```
Proof: output `installed from release v<version> (<target>)`, `$S/home/.local/bin/horch` links to `bin/horch`, `bin/horch help` runs. Corrupt the `.sha256` and rerun: `checksum mismatch`, exit 1. Source path: `env HOME=$S/home RUSTUP_HOME=$HOME/.rustup CARGO_HOME=$HOME/.cargo PATH=$HOME/.cargo/bin:/usr/bin:/bin HORCH_BUILD_FROM_SOURCE=1 sh scripts/install.sh` (expand `$HOME` before overriding it).

## Gotchas

- The script replaces `bin/horch` of this checkout; rerun Launch afterwards so doctor passes.

## Driving the GitHub install on Linux

Run from the repository root with a running Docker daemon. Each container has its own plugin registry and home directory.

```sh
for platform in linux/amd64 linux/arm64; do
  docker run --rm --platform "$platform" -i debian:bookworm-slim sh -s \
    < .claude/skills/verify/linux-install.sh || exit 1
done
docker run --rm --platform linux/arm64 -e HORCH_BUILD_FROM_SOURCE=1 -i rust:bookworm sh -s \
  < .claude/skills/verify/linux-install.sh
```

The release check compares the installed binary with the published musl archive, verifies the archive's SHA-256 digest, and confirms a fresh install rejects an invalid digest. The forced source check compares the installed binary with Cargo's output. Both run `horch help` and invoke `_hook` with a sample event. Use the separate hook escalation journey to verify event delivery from a running herdr server.
