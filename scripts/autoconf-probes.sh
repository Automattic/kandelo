#!/usr/bin/env bash
# Measure configure run-test answers on Kandelo: `xtask autoconf-probes`.
#
#   scripts/autoconf-probes.sh check                 # fail if sdk/config.site drifted
#   scripts/autoconf-probes.sh update                # rewrite the generated block
#   scripts/autoconf-probes.sh measure [--arch A] PACKAGE...   # compare one package
#
# Needs the kernel, the canonical rootfs and both musl sysroots (./run.sh
# setup, or ./run.sh partial shell). A full check configures every package in
# sdk/autoconf-probes.toml for wasm32 and wasm64 and takes about two hours, so
# run it under scripts/agent-job. See docs/sdk-guide.md.
set -euo pipefail
REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
exec bash "$REPO_ROOT/scripts/dev-shell.sh" bash -c '
    set -euo pipefail
    cd "$1"; shift
    host_target="$(rustc -vV | sed -n "s/^host: //p")"
    exec cargo run --locked --release -q -p xtask --target "$host_target" -- autoconf-probes "$@"
' autoconf-probes "$REPO_ROOT" "$@"
