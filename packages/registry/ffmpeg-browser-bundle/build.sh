#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
exec bash "$here/../../../scripts/build-lazy-wasm-bundle.sh" "${WASM_POSIX_DEP_FFMPEG_DIR:?resolver must provide ffmpeg}"
