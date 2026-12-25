type WasmValueType = "i32" | "i64";

interface WasmFunctionSignature {
  readonly parameters: readonly WasmValueType[];
  readonly result?: WasmValueType;
}

function unsignedLeb128(value: number): number[] {
  const bytes: number[] = [];
  do {
    let byte = value & 0x7f;
    value >>>= 7;
    if (value !== 0) byte |= 0x80;
    bytes.push(byte);
  } while (value !== 0);
  return bytes;
}

function wasmString(value: string): number[] {
  const bytes = Array.from(new TextEncoder().encode(value));
  return [...unsignedLeb128(bytes.length), ...bytes];
}

function section(id: number, payload: number[]): number[] {
  return [id, ...unsignedLeb128(payload.length), ...payload];
}

function signatures(
  pointerWidth: 4 | 8,
): Record<string, WasmFunctionSignature> {
  const pointer: WasmValueType = pointerWidth === 4 ? "i32" : "i64";
  const i32 = "i32" as const;
  const i64 = "i64" as const;
  return {
    kernel_memory_group_storage_prepare: { parameters: [pointer, i32, i32, i32, i32, pointer, i32], result: i32 },
    kernel_memory_group_storage_action: { parameters: [pointer, i32, i32, i64, i32, pointer, i32], result: i32 },
    kernel_memory_group_storage_fork: { parameters: [pointer, i32, pointer, i32, i32, pointer, i32], result: i32 },
    kernel_memory_group_storage_mapping: { parameters: [pointer, i32, i32, i64, i32, i64, i32], result: i32 },
    kernel_memory_group_storage_snapshot: { parameters: [i32, pointer, i32], result: i32 },
    kernel_alloc_scratch: {
      parameters: [i32],
      result: pointer,
    },
    kernel_commit_process_exit: {
      parameters: [i32],
      result: i32,
    },
    kernel_clear_fork_child: {
      parameters: [i32],
      result: i32,
    },
    kernel_create_process_with_stdio: {
      parameters: [i32, i32, i32],
      result: i32,
    },
    kernel_dequeue_signal: {
      parameters: [i32, i32, pointer, i32],
      result: i32,
    },
    kernel_drain_audio: {
      parameters: [pointer, i32],
      result: i32,
    },
    kernel_drain_wakeup_events: {
      parameters: [pointer, i32, i32],
      result: i32,
    },
    kernel_drain_wait_completions: {
      parameters: [pointer, i32, i32],
      result: i32,
    },
    kernel_take_pty_readiness_changed: {
      parameters: [],
      result: i32,
    },
    kernel_enum_procs: {
      parameters: [pointer, i32],
      result: i32,
    },
    kernel_exec_commit: {
      parameters: [i32, i32, i32],
      result: i32,
    },
    kernel_exec_target_cancel: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_exec_target_size: {
      parameters: [i32, i32],
      result: i64,
    },
    kernel_spawn_exec_commit: {
      parameters: [i32, i32, i32],
      result: i32,
    },
    kernel_initial_exec_commit: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_spawn_exec_target_prepare_handle: {
      parameters: [i32, i32, i64, pointer, i32],
      result: i32,
    },
    kernel_publish_spawn_child: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_fd_is_open: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_epoll_wake_indices: {
      parameters: [i32, i32, i32, pointer, i32],
      result: i32,
    },
    kernel_epoll_wait_token: {
      parameters: [i32, i32],
      result: i64,
    },
    kernel_epoll_wait_retry_state: {
      parameters: [i32, i32, i64, i64],
      result: i32,
    },
    kernel_epoll_wait_finish: {
      parameters: [i32, i32, i64],
      result: i32,
    },
    kernel_swap_poll_sigmask: {
      parameters: [i32, i32, i64],
      result: i32,
    },
    kernel_fd_supports_mmap_writeback: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_find_listener_fd_by_accept_wake: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_fork_process: {
      parameters: [i32, i32, i32],
      result: i32,
    },
    kernel_fork_launch_errno: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_ftruncate: {
      parameters: [i32, i64],
      result: i32,
    },
    kernel_get_cwd: {
      parameters: [i32, pointer, i32],
      result: i32,
    },
    kernel_get_dirfd_path: {
      parameters: [i32, i32, pointer, i32],
      result: i32,
    },
    kernel_get_fork_count: {
      parameters: [i32],
      result: i64,
    },
    kernel_rootfs_inspect_directory: {
      parameters: [pointer, i32, i32, pointer, i32],
      result: i32,
    },
    kernel_rootfs_take_compaction_request: {
      parameters: [],
      result: i32,
    },
    kernel_resolve_data: {
      parameters: [i32, pointer, i32],
      result: i32,
    },
    kernel_resolve_restart: {
      parameters: [i32],
      result: i32,
    },
    kernel_resolve_end: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_background_step: {
      parameters: [],
      result: i32,
    },
    kernel_rootfs_lazy_resource_limits: {
      parameters: [i32, pointer, i32],
      result: i32,
    },
    kernel_get_memory_pages: {
      parameters: [],
      result: i32,
    },
    kernel_get_parent_pid: {
      parameters: [i32],
      result: i32,
    },
    kernel_get_process_exit_signal: {
      parameters: [i32],
      result: i32,
    },
    kernel_get_process_exit_published: {
      parameters: [i32],
      result: i32,
    },
    kernel_image_request: {
      parameters: [i32, i64],
      result: i32,
    },
    kernel_get_process_exit_status: {
      parameters: [i32],
      result: i32,
    },
    kernel_get_fd_path: {
      parameters: [i32, i32, pointer, i32],
      result: i32,
    },
    kernel_get_fd_accept_wake_idx: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_get_fd_pipe_idx: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_get_socket_timeout_ms: {
      parameters: [i32, i32, i32],
      result: i64,
    },
    kernel_get_process_exec_generation: {
      parameters: [i32, pointer, i32],
      result: i32,
    },
    kernel_group_memory_thread_control_reuse: { parameters: [i32, i32, i32], result: i64 },
    kernel_group_memory_thread_control_release: { parameters: [i32, i32, i32, i32, i32, i32, i32], result: i32 },
    kernel_group_memory_change_prepare: { parameters: [i32, i32, pointer, i32, pointer, i32], result: i32 },
    kernel_group_owned_mapping_prepare: { parameters: [i32, i32, i32, pointer, i32, pointer, i32], result: i32 },
    kernel_group_owned_mapping_validate: { parameters: [i32, i32, i32, i64, pointer, i32], result: i32 },
    kernel_group_memory_change_read: { parameters: [i32, i32, i32, i32, i32, i32, pointer, i32], result: i32 },
    kernel_group_memory_layout_install: { parameters: [pointer, i32], result: i32 },
    kernel_group_memory_exec_prepare: { parameters: [i32, i32, i32, pointer, i32], result: i32 },
    kernel_group_memory_exec_layout: { parameters: [pointer, i32], result: i32 },
    kernel_group_memory_exec_action: { parameters: [pointer, i32, i32], result: i32 },
    kernel_group_memory_break: { parameters: [i32, i32], result: i64 },
    kernel_group_memory_fork: { parameters: [i32, i32, i32, i32, i32, i32, i32, i32], result: i32 },
    kernel_group_memory_change_validate: { parameters: [i32, i32, i32, i32, pointer, i32], result: i32 },
    kernel_group_memory_change_commit: { parameters: [i32, i32, i32, i32], result: i32 },
    kernel_group_memory_change_cancel: { parameters: [i32, i32, i32, i32], result: i32 },
    kernel_memory_group_protocol_version: { parameters: [], result: i32 },
    kernel_memory_group_capabilities: { parameters: [], result: i32 },
    kernel_memory_group_configure_machine: { parameters: [i64, i32, i32], result: i32 },
    kernel_memory_group_launch_target: { parameters: [i32], result: i64 },
    kernel_exec_target_backend: { parameters: [i32, i32], result: i32 },
    kernel_memory_group_launch_create: { parameters: [i32, pointer, i32], result: i32 },
    kernel_memory_group_prepare_process: { parameters: [i32, i32, i32, i32], result: i32 },
    kernel_memory_group_retire_image: { parameters: [i32, i32, i32], result: i32 },
    kernel_memory_group_snapshot: {
      parameters: [i32,pointer,i32],
      result:i32,
    },
    kernel_memory_group_task_receipt: {
      parameters: [i32,i32,pointer,i32],
      result:i32,
    },
    kernel_memory_group_task_action: {
      parameters: [pointer,i32,i32],
      result:i32,
    },
    kernel_get_process_state: {
      parameters: [i32],
      result: i32,
    },
    kernel_generate_host_signal: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_has_sa_nocldstop: {
      parameters: [i32],
      result: i32,
    },
    kernel_getrusage: {
      parameters: [i32, pointer, i32],
      result: i32,
    },
    kernel_getsockopt: {
      parameters: [i32, i32, i32, pointer, i32, pointer, i32],
      result: i32,
    },
    kernel_setsockopt: {
      parameters: [i32, i32, i32, pointer, i32],
      result: i32,
    },
    kernel_handle_channel: {
      parameters: [pointer, i32, i32, i64],
      result: i32,
    },
    kernel_handle_channel_record: {
      parameters: [pointer, i32, i32],
      result: i32,
    },
    kernel_handle_channel_record_complete: {
      parameters: [pointer, i32, i32, i32, i32],
      result: i32,
    },
    kernel_handle_guest_io: { parameters: [pointer, i32, i32, i64], result: i32 },
    kernel_blocking_retry_token: {
      parameters: [i32, i32, i32],
      result: i64,
    },
    kernel_blocking_retry_release: {
      parameters: [i32, i32, i64],
      result: i32,
    },
    kernel_owned_mapping_finish: {
      parameters: [i32, i32, i32, i64, i32],
      result: i32,
    },
    kernel_inject_datagram: {
      parameters: [
        i32, i32, i32, i32, i32, i32,
        i32, i32, i32, i32, i32,
        pointer, i32,
      ],
      result: i32,
    },
    kernel_inject_mouse_event: {
      parameters: [i32, i32, i32],
      // The production export is void. Returning an ignored i32 keeps this
      // compact fixture's one-result encoder simple while still exercising a
      // genuine Wasm function and the exact gated export lookup.
      result: i32,
    },
    kernel_give_back_thread_slot: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_input_event: {
      parameters: [i32, i32, i32, i32],
      result: i32,
    },
    kernel_ioctl: {
      parameters: [i32, i32, pointer, i32, i32],
      result: i32,
    },
    kernel_is_fd_nonblock: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_ipc_shm_read_chunk: {
      parameters: [i32, i32, pointer, i32],
      result: i32,
    },
    kernel_ipc_shm_write_chunk: {
      parameters: [i32, i32, pointer, i32],
      result: i32,
    },
    kernel_ipc_shm_lookup_mapping_for_task: {
      parameters: [i32, i32, pointer],
      result: i64,
    },
    // Kernel-owned shared mappings (SysV attachments and kernel-file
    // MAP_SHARED). The table is Rust-owned; these are the host's entry points.
    kernel_shared_mapping_process_count: { parameters: [i32], result: i32 },
    kernel_shared_mapping_sync_process: { parameters: [i32, i32], result: i32 },
    kernel_shared_mapping_release_process: {
      parameters: [i32, i32, i32],
      result: i32,
    },
    kernel_shared_mapping_inherit: { parameters: [i32, i32, i64], result: i32 },
    kernel_shared_mapping_sysv_drop_mapping: {
      parameters: [i32, pointer, i32, i32],
      result: i32,
    },
    kernel_shared_mapping_sysv_publish_mapping: {
      parameters: [i32, pointer, i32, i32],
      result: i32,
    },
    kernel_shared_mapping_sysv_sync_segment: {
      parameters: [i32],
      result: i32,
    },
    kernel_shared_mapping_sysv_track: {
      parameters: [i32, pointer, i32, i32, i32],
      result: i32,
    },
    kernel_shared_mapping_file_track: {
      parameters: [i32, i64, i32, i64, i64, i32, i64],
      result: i32,
    },
    kernel_shared_mapping_flush: { parameters: [i32, i64, i64], result: i32 },
    kernel_report_host_mapping_writeback_error: { parameters: [i32, i64, i64, i64, i32], result: i32 },
    kernel_shared_mapping_unmap: { parameters: [i32, i64, i64], result: i32 },
    kernel_shared_mapping_remap: {
      parameters: [i32, i64, i64, i64],
      result: i32,
    },
    kernel_shared_mapping_prepare_write: {
      parameters: [i32, i64, i64],
      result: i32,
    },
    kernel_shared_mapping_protect: {
      parameters: [i32, i64, i64, i32],
      result: i32,
    },
    kernel_ipc_shm_record_mapping_for_process: {
      parameters: [i32, pointer, i32, i32],
      result: i32,
    },
    kernel_ipc_shm_record_mapping_for_task: {
      parameters: [i32, i32, pointer, i32, i32],
      result: i32,
    },
    kernel_ipc_shmat_for_process: {
      parameters: [i32, i32, i32, i32],
      result: i32,
    },
    kernel_ipc_shmat_for_task: {
      parameters: [i32, i32, i32, i32, i32],
      result: i32,
    },
    kernel_ipc_shmdt_for_process: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_ipc_shmdt_addr: {
      parameters: [pointer],
      result: i32,
    },
    kernel_ipc_shmdt_addr_for_process: {
      parameters: [i32, pointer],
      result: i32,
    },
    kernel_ipc_shmdt_addr_for_task: {
      parameters: [i32, i32, pointer],
      result: i32,
    },
    kernel_ipc_shmdt_for_task: {
      parameters: [i32, i32, i32],
      result: i32,
    },
    kernel_mq_drain_notification: {
      parameters: [pointer, i32],
      result: i32,
    },
    kernel_mark_process_failed: {
      parameters: [i32, i32, i32],
      result: i32,
    },
    kernel_kms_commit_count: {
      parameters: [i32],
      result: i64,
    },
    kernel_kms_last_frame_us: {
      parameters: [i32],
      result: i64,
    },
    kernel_pipe2: {
      parameters: [i32, pointer, i32],
      result: i32,
    },
    kernel_pipe_close_read: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_pipe_close_write: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_pipe_has_readers: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_pipe_is_read_open: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_pipe_is_write_open: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_pipe_read: {
      parameters: [i32, i32, pointer, i32],
      result: i32,
    },
    kernel_pipe_write: {
      parameters: [i32, i32, pointer, i32],
      result: i32,
    },
    kernel_pcm_claim_transport: {
      parameters: [i32],
      result: i32,
    },
    kernel_pcm_clock_update: {
      parameters: [i32],
      result: i32,
    },
    kernel_pcm_reconcile: {
      parameters: [],
      result: i32,
    },
    kernel_pcm_transport_len: {
      parameters: [],
      result: i32,
    },
    kernel_pcm_transport_ptr: {
      parameters: [],
      result: i32,
    },
    kernel_poll: {
      parameters: [pointer, i32, i32, i32],
      result: i32,
    },
    kernel_process_metadata_begin: {
      parameters: [i32],
      result: i32,
    },
    kernel_process_metadata_cancel: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_process_metadata_commit: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_exec_request_begin: {
      parameters: [i32, i32, i32, i64, i64, i64, i32],
      result: i32,
    },
    kernel_exec_request_first: { parameters: [i32, pointer, pointer], result: i32 },
    kernel_exec_request_of_spawn: { parameters: [i32, i32], result: i32 },
    kernel_exec_request_resolve: { parameters: [i32, i32, i32], result: i32 },
    kernel_exec_request_resolve_image: { parameters: [i32, i32, pointer, pointer], result: i32 },
    kernel_exec_target_read: { parameters: [i32, i32, i64, pointer, pointer], result: i32 },
    kernel_exec_request_end: { parameters: [i32, i32], result: i32 },
    kernel_exec_request_read: {
      parameters: [i32, i32, i32, i32, pointer, i32],
      result: i32,
    },
    kernel_process_metadata_stage: {
      parameters: [i32, i32, i32, pointer, i32],
      result: i32,
    },
    kernel_process_secure_exec: {
      parameters: [i32],
      result: i32,
    },
    kernel_pty_create: {
      parameters: [i32],
      result: i32,
    },
    kernel_pick_signal_target_tid: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_pty_master_read: {
      parameters: [i32, pointer, i32],
      result: i32,
    },
    kernel_pty_master_write: {
      parameters: [i32, pointer, i32],
      result: i32,
    },
    kernel_read_proc_maps: {
      parameters: [i32, pointer, i32],
      result: i32,
    },
    kernel_remove_process: {
      parameters: [i32],
      result: i32,
    },
    kernel_reserve_host_region_at: {
      parameters: [i32, pointer, pointer],
      result: pointer,
    },
    kernel_rootfs_rename_file: {
      parameters: [pointer, i32, pointer, i32],
      result: i32,
    },
    kernel_reap_exited_child: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_recv: {
      parameters: [i32, pointer, i32, i32],
      result: i32,
    },
    kernel_select: {
      parameters: [
        i32,
        pointer, i32,
        pointer, i32,
        pointer, i32,
        i32,
      ],
      result: i32,
    },
    kernel_send: {
      parameters: [i32, pointer, i32, i32],
      result: i32,
    },
    kernel_set_cwd: {
      parameters: [i32, pointer, i32],
      result: i32,
    },
    kernel_set_brk_base: {
      parameters: [i32, pointer],
      result: i32,
    },
    kernel_set_brk_limit: {
      parameters: [i32, pointer],
      result: i32,
    },
    kernel_set_process_credentials: {
      parameters: [i32, i32, i32],
      result: i32,
    },
    kernel_set_current_tid: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_set_input_canvas_dims: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_set_max_addr: {
      parameters: [i32, pointer],
      result: i32,
    },
    kernel_set_mmap_base: {
      parameters: [i32, pointer],
      result: i32,
    },
    kernel_set_main_channel_addr: {
      parameters: [i32, i64],
      result: i32,
    },
    kernel_set_process_pointer_width: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_signal_suppress_restart: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_socketpair: {
      parameters: [i32, i32, i32, pointer, i32],
      result: i32,
    },
    kernel_spawn_process: {
      parameters: [i32, i32, i64, i32, i64, i32],
      result: i32,
    },
    kernel_tcgetattr: {
      parameters: [i32, pointer, i32],
      result: i32,
    },
    kernel_tcsetattr: {
      parameters: [i32, i32, pointer, i32],
      result: i32,
    },
    kernel_thread_exit: {
      parameters: [i32, i32, i32],
      result: i64,
    },
    kernel_wait_next_timeout_ns: {
      parameters: [],
      result: i64,
    },
    kernel_thread_has_deliverable: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_trace_syscall: {
      parameters: [i32, i32, i32, i32, i32, i32, i32, i32, i32, i32, i32, i32, i32, i32, i32],
    },
    kernel_syscall_history: {
      parameters: [i32, pointer, i32],
      result: i32,
    },
    kernel_syscall_history_forget: {
      parameters: [i32],
    },
    kernel_inject_connection: {
      parameters: [i32, i32, i32, i32, i32, i32, i32, i32],
      result: i32,
    },
    kernel_tcp_connection_id: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_reset_tcp_connection: {
      parameters: [i32, i32, i32],
      result: i32,
    },
    kernel_report_tcp_peer_reset: {
      parameters: [i32, i32, i32, i32],
      result: i32,
    },
    kernel_pick_tcp_listener_target: {
      parameters: [i32, i32, pointer, i32],
      result: i32,
    },
    kernel_take_process_timer_cleanup: {
      parameters: [i32, pointer, i32],
      result: i32,
    },
    kernel_take_vfork_slot: {
      parameters: [i32, pointer, i32],
      result: i32,
    },
    kernel_thread_create: {
      parameters: [i32, i32, i64, pointer, i32],
      result: i32,
    },
    kernel_thread_launch_failed: {
      parameters: [i32, i32, i32],
      result: i32,
    },
    kernel_transfer_scratch_begin: {
      parameters: [pointer],
      result: i64,
    },
    kernel_transfer_scratch_pointer: {
      parameters: [i64],
      result: pointer,
    },
    kernel_transfer_scratch_capacity: {
      parameters: [i64],
      result: pointer,
    },
    kernel_transfer_scratch_cancel: {
      parameters: [i64],
      result: i32,
    },
    kernel_transfer_io_execute: {
      parameters: [i32, i32, i64, pointer, i32, i32, i64, i64],
      result: i32,
    },
    kernel_entropy_read_step: { parameters: [i32, i32, i64, i32], result: i32 },
    kernel_entropy_read_cancel: { parameters: [i32, i32, i64], result: i32 },
    kernel_transfer_channel_execute: {
      parameters: [i32, i32, i64, i64],
      result: i32,
    },
    kernel_truncate: {
      parameters: [pointer, i32, i64],
      result: i32,
    },
    kernel_uname: {
      parameters: [pointer, i32],
      result: i32,
    },
    kernel_validate_task: {
      parameters: [i32, i32],
      result: i32,
    },
    kernel_vblank: {
      parameters: [],
      // The production export is void. Returning an ignored i32 keeps this
      // compact fixture's one-result encoder simple while exercising a
      // genuine gated Wasm call.
      result: i32,
    },
    kernel_kms_take_vblank_wake: {
      parameters: [],
      result: i32,
    },
    kernel_vblank_elapsed: {
      parameters: [i32],
      result: i32,
    },
    kernel_set_wait_queue_enabled: {
      parameters: [i32],
      result: i32,
    },
    kernel_wait_deadline_open: {
      // (pid, tid, kind, timeout_ms) -> handle
      parameters: [i32, i32, i32, i64],
      result: i64,
    },
    kernel_wait_deadline_remaining_ns: {
      parameters: [i64],
      result: i64,
    },
    kernel_wait_deadline_close: {
      parameters: [i64],
      result: i32,
    },
    kernel_wait_retire_process: {
      parameters: [i32],
      result: i32,
    },
  };
}

/** `kernel_wait_deadline_remaining_ns` sentinel for "live wait, no deadline". */
const TEST_WAIT_NO_DEADLINE = -(2n ** 63n);

/**
 * A faithful stand-in for the kernel's wait-deadline exports.
 *
 * These are not neutral no-ops on purpose. A double that answered "plenty of
 * time left" would make every timeout test pass while proving nothing, which
 * is precisely how a divergence stays invisible. This keeps the real
 * contract: monotonic remaining time, handles that are never reused, and
 * `-ESRCH` for a handle the kernel does not hold.
 */
export function createWaitDeadlineTestDouble(): Record<string, unknown> {
  const ESRCH = 3;
  const deadlines = new Map<bigint, { pid: number; deadlineNs: bigint | null }>();
  let next = 1n;
  const nowNs = (): bigint => BigInt(Math.round(performance.now() * 1_000_000));
  return {
    kernel_set_wait_queue_enabled: () => 0,
    kernel_wait_deadline_open: (
      pid: number,
      _tid: number,
      _kind: number,
      timeoutMs: bigint,
    ) => {
      const handle = next++;
      deadlines.set(handle, {
        pid: Number(pid),
        deadlineNs: timeoutMs < 0n ? null : nowNs() + timeoutMs * 1_000_000n,
      });
      return handle;
    },
    kernel_wait_deadline_remaining_ns: (handle: bigint) => {
      const entry = deadlines.get(handle);
      if (entry === undefined) return BigInt(-ESRCH);
      if (entry.deadlineNs === null) return TEST_WAIT_NO_DEADLINE;
      const remaining = entry.deadlineNs - nowNs();
      return remaining > 0n ? remaining : 0n;
    },
    kernel_wait_deadline_close: (handle: bigint) =>
      deadlines.delete(handle) ? 1 : 0,
    kernel_wait_retire_process: (pid: number) => {
      let dropped = 0;
      for (const [handle, entry] of deadlines) {
        if (entry.pid !== Number(pid)) continue;
        deadlines.delete(handle);
        dropped++;
      }
      return dropped;
    },
  };
}

/**
 * Build genuine Wasm exports that forward to mutable JavaScript test doubles.
 *
 * Production scratch regions reject structural `{ exports }` objects. Tests
 * keep that invariant honest by importing their mocks into a real module and
 * re-exporting the resulting native WebAssembly functions. The resolver is
 * intentionally late-bound so a test may replace a mock without mutating the
 * non-extensible genuine exports namespace.
 */
export function createKernelScratchTestInstance(
  pointerWidth: 4 | 8,
  memory: WebAssembly.Memory,
  resolveExports: () => Record<string, unknown>,
  allocator: (capacity: number) => number | bigint,
  memoryAddressWidth: 4 | 8 = 4,
  includedExports?: readonly string[],
  excludedExports: readonly string[] = [],
): WebAssembly.Instance {
  // Every blocking call asks the kernel how long is left on its deadline, so
  // these belong to the baseline contract the way `kernel_alloc_scratch` does
  // -- not to a test's opt-in list. A fixture that omitted them would report a
  // stale-kernel failure instead of the behaviour under test. `excludedExports`
  // still removes them, which is how a required-export test proves the host
  // fails loudly without them.
  const ALWAYS_EXPORTED = [
    "kernel_alloc_scratch",
    "kernel_set_wait_queue_enabled",
    "kernel_wait_deadline_open",
    "kernel_wait_deadline_remaining_ns",
    "kernel_wait_deadline_close",
    "kernel_wait_retire_process",
  ];
  const selected = includedExports === undefined
    ? undefined
    : new Set([...ALWAYS_EXPORTED, ...includedExports]);
  const excluded = new Set(excludedExports);
  const entries = Object.entries(signatures(pointerWidth)).filter(
    ([name]) =>
      (selected?.has(name) ?? true)
      && !excluded.has(name),
  );
  if (selected !== undefined) {
    const known = new Set(entries.map(([name]) => name));
    for (const name of selected) {
      if (!known.has(name)) {
        throw new Error(`missing test Wasm signature for ${name}`);
      }
    }
  }
  const memoryIsShared = typeof SharedArrayBuffer !== "undefined"
    && memory.buffer instanceof SharedArrayBuffer;
  const valueType = (type: WasmValueType): number =>
    type === "i32" ? 0x7f : 0x7e;
  const typePayload: number[] = [
    ...unsignedLeb128(entries.length),
  ];
  const importPayload: number[] = [
    ...unsignedLeb128(entries.length + 1),
    ...wasmString("scratch"),
    ...wasmString("memory"),
    2, // memory import
    ...(memoryIsShared
      // WHY: Wasm import types distinguish shared and unshared memories.
      // Shared memories require an advertised maximum; the broad wasm32
      // ceiling accepts every valid test-memory maximum while preserving the
      // exact shared-state bit that instance identity validation relies on.
      ? [
          memoryAddressWidth === 8 ? 0x07 : 0x03,
          0,
          ...unsignedLeb128(65_536),
        ]
      : [memoryAddressWidth === 8 ? 0x04 : 0x00, 0]),
  ];
  const exportPayload: number[] = [
    ...unsignedLeb128(entries.length + 1),
    ...wasmString("memory"),
    2,
    0,
  ];
  const imports: Record<string, (...args: Array<number | bigint>) => number | bigint | void>
    = {};
  const waitDeadlineDefaults = createWaitDeadlineTestDouble() as
    Record<string, unknown>;

  entries.forEach(([name, signature], index) => {
    typePayload.push(
      0x60,
      ...unsignedLeb128(signature.parameters.length),
      ...signature.parameters.map(valueType),
      ...(signature.result === undefined ? [0] : [1, valueType(signature.result)]),
    );
    importPayload.push(
      ...wasmString("scratch"),
      ...wasmString(name),
      0,
      ...unsignedLeb128(index),
    );
    exportPayload.push(
      ...wasmString(name),
      0,
      ...unsignedLeb128(index),
    );
    imports[name] = (...args) => {
      if (name === "kernel_alloc_scratch") {
        return allocator(Number(args[0]));
      }
      // WHY a built-in default for the wait-deadline exports and nothing else:
      // every blocking call now asks the kernel how long is left, so requiring
      // each of ~200 test doubles to restate that contract would make the
      // fixture, not the behaviour, decide which tests can run. The default is
      // faithful (see createWaitDeadlineTestDouble), and a test that wants to
      // inject a fault still overrides it through resolveExports.
      const implementation = resolveExports()[name]
        ?? waitDeadlineDefaults[name];
      // Ordinary synthetic descriptors are not entropy producers. Tests for
      // entropy continuations override these exports explicitly.
      if (implementation === undefined && name === "kernel_entropy_read_cancel") return 0;
      // Every channel syscall is reported to the kernel's syscall trace and
      // failure history, and every process removal forgets that history.
      // Fixtures that do not model the trace have nothing to record; a test
      // that checks the trace still supplies these exports.
      if (implementation === undefined
        && (name === "kernel_trace_syscall" || name === "kernel_syscall_history_forget")) {
        return;
      }
      // Structural fixtures without terminal mutations have no coalesced
      // readiness to consume. Explicit mocks still support fault injection.
      if (name === "kernel_take_pty_readiness_changed" && implementation === undefined) {
        return 0;
      }
      // Neutral fresh-process generation for fixtures not modeling exec.
      // Generation/exec tests override this real scratch-writing export;
      // excluding the export still proves mandatory-export refusal.
      if (name === "kernel_get_process_exec_generation" && implementation === undefined) {
        if (Number(args[2]) !== 8) return -22;
        new DataView(memory.buffer).setBigUint64(Number(args[1]), 0n, true);
        return 8;
      }
      if (typeof implementation !== "function") {
        throw new Error(`missing test implementation for ${name}`);
      }
      const result = Reflect.apply(implementation, undefined, args);
      if (signature.result === undefined) return;
      return signature.result === "i64"
        ? BigInt(result as bigint | number)
        : Number(result);
    };
  });

  const bytes = new Uint8Array([
    0x00, 0x61, 0x73, 0x6d,
    0x01, 0x00, 0x00, 0x00,
    ...section(1, typePayload),
    ...section(2, importPayload),
    ...section(7, exportPayload),
  ]);
  const module = new WebAssembly.Module(bytes);
  return new WebAssembly.Instance(module, {
    scratch: {
      ...imports,
      memory,
    },
  });
}
