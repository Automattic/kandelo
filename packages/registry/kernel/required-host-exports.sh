#!/usr/bin/env bash

wasm_require_kernel_host_exports() {
    local path="$1" snapshot="$2" names name
    local exports=()
    # The ABI snapshot and the host adapter's TypeScript list come from the
    # same Rust definitions. Package validation consumes the snapshot.
    if ! names="$(jq -er '.host_adapter.required_kernel_exports[]' "$snapshot")"; then
        echo "ERROR: could not read required kernel exports from $snapshot." >&2
        return 1
    fi
    while IFS= read -r name; do
        exports+=("$name")
    done <<<"$names"
    wasm_require_exports "$path" "${exports[@]}"
}
