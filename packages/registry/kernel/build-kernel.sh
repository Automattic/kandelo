#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
# WHY: cargo's lock serializes builds in a shared target dir, but the copy
# out of $OUT below runs after cargo releases it, so a concurrent resolve
# could swap the file mid-copy. A resolver build gets a private target dir
# under its work root; a standalone run keeps the checkout's target/.
if [ -z "${CARGO_TARGET_DIR:-}" ] && [ -n "${WASM_POSIX_DEP_WORK_DIR:-}" ]; then
    CARGO_TARGET_DIR="$WASM_POSIX_DEP_WORK_DIR/target"
fi
CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
export CARGO_TARGET_DIR
OUT="$CARGO_TARGET_DIR/wasm32-unknown-unknown/release/kandelo_kernel.wasm"
source "$REPO_ROOT/scripts/wasm-artifact-guards.sh"

cd "$REPO_ROOT"

if ! cargo -V | grep -q 'nightly'; then
    if command -v nix >/dev/null 2>&1; then
        echo "build-kernel: active cargo is not nightly; re-entering scripts/dev-shell.sh" >&2
        exec bash "$REPO_ROOT/scripts/dev-shell.sh" bash "$SCRIPT_DIR/build-kernel.sh"
    fi
    echo "build-kernel: active cargo does not support -Z build-std and nix is unavailable" >&2
    exit 1
fi

# --locked: never rewrite the checkout's Cargo.lock from a package build.
# KIFS authenticates every data block and index page. Optimize the compression
# rounds for throughput within the otherwise size-optimized kernel.
cargo --config 'profile.release.package.sha2.opt-level=3' build --locked --release -p kandelo -Z build-std=core,alloc

if [ ! -f "$OUT" ]; then
    echo "build-kernel: expected output not found: $OUT" >&2
    exit 1
fi

wasm_require_exports "$OUT" \
    __abi_version \
    kernel_alloc_scratch \
    kernel_background_step \
    kernel_blocking_retry_release \
    kernel_blocking_retry_token \
    kernel_commit_process_exit \
    kernel_create_process \
    kernel_create_process_with_stdio \
    kernel_dequeue_signal \
    kernel_device_pinned_frames \
    kernel_drain_wait_completions \
    kernel_entropy_read_cancel \
    kernel_entropy_read_step \
    kernel_exchange_activate \
    kernel_exchange_add_entry \
    kernel_exchange_agent_failed \
    kernel_exchange_begin \
    kernel_exchange_cancel \
    kernel_exchange_commit \
    kernel_exchange_configure \
    kernel_exchange_configure_activation \
    kernel_exchange_consumer_present \
    kernel_exchange_drain_notifications \
    kernel_exchange_init \
    kernel_exchange_output_end \
    kernel_exchange_read_output \
    kernel_exchange_release_output \
    kernel_exchange_set_listener \
    kernel_exchange_stream_end \
    kernel_exchange_stream_push \
    kernel_exchange_stream_read \
    kernel_exchange_stream_start \
    kernel_exchange_take_pending \
    kernel_exec_commit \
    kernel_exec_target_admit \
    kernel_exec_target_cancel \
    kernel_exec_target_prepare \
    kernel_exec_target_read \
    kernel_exec_target_size \
    kernel_fork_process \
    kernel_get_cwd \
    kernel_get_dirfd_path \
    kernel_get_fd_path \
    kernel_get_parent_pid \
    kernel_get_process_exec_generation \
    kernel_get_process_exit_published \
    kernel_get_process_exit_signal \
    kernel_get_process_state \
    kernel_get_socket_timeout_ms \
    kernel_handle_channel \
    kernel_handle_channel_record \
    kernel_handle_guest_io \
    kernel_has_sa_nocldstop \
    kernel_host_adapter_manifest_len \
    kernel_host_adapter_manifest_ptr \
    kernel_initial_exec_commit \
    kernel_install_host_stdin_pipe \
    kernel_ipc_shm_lookup_mapping_for_task \
    kernel_ipc_shm_record_mapping_for_process \
    kernel_ipc_shm_record_mapping_for_task \
    kernel_ipc_shmat_for_process \
    kernel_ipc_shmat_for_task \
    kernel_ipc_shmdt_addr_for_process \
    kernel_ipc_shmdt_addr_for_task \
    kernel_ipc_shmdt_for_process \
    kernel_ipc_shmdt_for_task \
    kernel_is_fd_nonblock \
    kernel_kgpu_complete \
    kernel_kgpu_drain \
    kernel_kgpu_reset \
    kernel_kgpu_set_display \
    kernel_kgpu_set_renderer \
    kernel_kgpu_watchdog \
    kernel_kms_report_display \
    kernel_mark_process_signaled \
    kernel_pcm_claim_transport \
    kernel_pcm_clock_update \
    kernel_pcm_reconcile \
    kernel_pcm_transport_len \
    kernel_pcm_transport_ptr \
    kernel_pick_signal_target_tid \
    kernel_pick_tcp_listener_target \
    kernel_pipe_has_readers \
    kernel_posix_timer_fire \
    kernel_process_attach_exe_handle \
    kernel_process_attach_exe_path \
    kernel_process_metadata_begin \
    kernel_process_metadata_cancel \
    kernel_process_metadata_commit \
    kernel_process_metadata_read \
    kernel_process_metadata_stage \
    kernel_process_secure_exec \
    kernel_psync_admit_image \
    kernel_publish_process_exit \
    kernel_publish_spawn_child \
    kernel_reap_exited_child \
    kernel_remove_process \
    kernel_reset_tcp_connection \
    kernel_resolve_data \
    kernel_resolve_end \
    kernel_resolve_restart \
    kernel_rootfs_take_compaction_request \
    kernel_set_current_tid \
    kernel_set_cwd \
    kernel_set_main_channel_addr \
    kernel_spawn_exec_commit \
    kernel_spawn_exec_target_prepare \
    kernel_spawn_exec_target_prepare_handle \
    kernel_spawn_process \
    kernel_take_process_timer_cleanup \
    kernel_tcp_connection_id \
    kernel_thread_exit \
    kernel_thread_has_deliverable \
    kernel_transfer_channel_execute \
    kernel_transfer_io_execute \
    kernel_transfer_scratch_begin \
    kernel_transfer_scratch_cancel \
    kernel_transfer_scratch_capacity \
    kernel_transfer_scratch_pointer \
    kernel_validate_task \
    kernel_wait_next_timeout_ns

wasm_require_target_aware_exec_authority "$OUT"

if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
    # WHY: a resolver build owns only its sealed output directory. Writing a
    # checkout-wide resolver mirror here would leak an untracked side effect
    # across package transactions and destroy the caller's candidate identity.
    mkdir -p "$WASM_POSIX_DEP_OUT_DIR"
    cp "$OUT" "$WASM_POSIX_DEP_OUT_DIR/kandelo-kernel.wasm"
    echo "build-kernel: installed $WASM_POSIX_DEP_OUT_DIR/kandelo-kernel.wasm"
    exit 0
fi

# NOTE: standalone (non-resolver) runs used to also `install_local_binary
# kernel "$OUT" kandelo-kernel.wasm` here, writing a second, ambient
# `local-binaries/kandelo-kernel.wasm` copy alongside the engine's own
# canonical `local-binaries/source-only-v1/kernel.wasm`. That is the
# divergent second copy the single-tier design
# (docs/plans/2026-08-26-unified-build-front-door-design.md, "Component 2:
# One artifact tier") intends to eliminate: the engine is the sole owner of
# where a built kernel lives, so a standalone build-kernel.sh run installs
# only the host/wasm copy below, which is a distinct, still-needed
# convenience path (e.g. for a dev-server kernel), not a resolver tier.
mkdir -p "$REPO_ROOT/host/wasm"
cp "$OUT" "$REPO_ROOT/host/wasm/kandelo-kernel.wasm"
echo "build-kernel: installed host/wasm/kandelo-kernel.wasm"
