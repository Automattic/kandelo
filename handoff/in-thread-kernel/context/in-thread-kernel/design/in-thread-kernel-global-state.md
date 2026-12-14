# In-thread kernel: global-state inventory (snapshot)

A record for [the in-thread kernel design](2026-12-13-in-thread-kernel-design.md),
taken at `466083358d` on 2026-12-13. It lists every non-test `static` item in
`crates/kernel/src` and `crates/runtime-core/src` and classifies it by how it
is synchronized today. Method: a line scan for `static NAME: TYPE = ...`
outside `#[cfg(test)]` items and `thread_local!` blocks, classified by the
type and initializer text (atomics; `spin::Mutex`/`Mutex`/`Locked`;
`UnsafeCell`/`Cell`/`RefCell` wrappers with `unsafe impl Sync`, which rely on
the host serializing every kernel entry; metadata budgets; immutable tables).
It is a snapshot, not maintained data: regenerate it when planning a lock
split.

Total non-test statics: 142

- UnsafeCell/Cell global (relies on serialization): 59
- atomic: 48
- lock (spin/Mutex): 14
- other: 12
- budget counter (atomics inside): 8
- immutable table: 1

| File:line | Static | Kind | Type |
|---|---|---|---|
| `kernel/src/wasm_api.rs:1548` | `GKL_DEPTH` | UnsafeCell/Cell global (relies on serialization) | `KernelCounter` |
| `kernel/src/wasm_api.rs:1553` | `ORPHANED_GROUP_SIGNALS` | UnsafeCell/Cell global (relies on serialization) | `KernelCounter` |
| `runtime-core/src/audio.rs:153` | `LAST_RECONCILED_CONSUMER` | UnsafeCell/Cell global (relies on serialization) | `KernelCursor` |
| `runtime-core/src/clipboard.rs:82` | `GLOBAL` | UnsafeCell/Cell global (relies on serialization) | `GlobalClipboard` |
| `runtime-core/src/descriptor_backing.rs:428` | `EVENTFDS` | UnsafeCell/Cell global (relies on serialization) | `GlobalBackingTable<EventFdState>` |
| `runtime-core/src/descriptor_backing.rs:429` | `TIMERFDS` | UnsafeCell/Cell global (relies on serialization) | `GlobalBackingTable<TimerFdState>` |
| `runtime-core/src/descriptor_backing.rs:430` | `SIGNALFDS` | UnsafeCell/Cell global (relies on serialization) | `GlobalBackingTable<SignalFdState>` |
| `runtime-core/src/descriptor_backing.rs:431` | `MEMFDS` | UnsafeCell/Cell global (relies on serialization) | `GlobalBackingTable<MemFdBacking>` |
| `runtime-core/src/descriptor_backing.rs:432` | `PROCFS_BUFS` | UnsafeCell/Cell global (relies on serialization) | `GlobalBackingTable<ProcfsBacking>` |
| `runtime-core/src/descriptor_backing.rs:433` | `SYNTHETIC_REGULARS` | UnsafeCell/Cell global (relies on serialization) | `GlobalBackingTable<SyntheticRegularBacking>` |
| `runtime-core/src/descriptor_backing.rs:435` | `PCM_STREAMS` | UnsafeCell/Cell global (relies on serialization) | `GlobalBackingTable<crate::audio::PcmStream>` |
| `runtime-core/src/dri/bo.rs:301` | `REGISTRY` | UnsafeCell/Cell global (relies on serialization) | `GlobalBoRegistry` |
| `runtime-core/src/dri/fence.rs:177` | `GLOBALS` | UnsafeCell/Cell global (relies on serialization) | `GlobalCell` |
| `runtime-core/src/dri/kgpu/mod.rs:1787` | `SHARED` | UnsafeCell/Cell global (relies on serialization) | `SharedGlobal` |
| `runtime-core/src/dri/kgpu/mod.rs:2427` | `RETIRED` | UnsafeCell/Cell global (relies on serialization) | `RetiredGlobal` |
| `runtime-core/src/dri/kms.rs:476` | `DEVICE` | UnsafeCell/Cell global (relies on serialization) | `GlobalDevice` |
| `runtime-core/src/dri/master.rs:20` | `MASTER` | UnsafeCell/Cell global (relies on serialization) | `GlobalMaster` |
| `runtime-core/src/dri/sync_file.rs:57` | `LIVE` | UnsafeCell/Cell global (relies on serialization) | `LiveCell` |
| `runtime-core/src/dri/syncobj.rs:137` | `GLOBALS` | UnsafeCell/Cell global (relies on serialization) | `GlobalCell` |
| `runtime-core/src/exchange/activation.rs:125` | `GLOBAL` | UnsafeCell/Cell global (relies on serialization) | `Global` |
| `runtime-core/src/exchange/batches.rs:173` | `GLOBAL` | UnsafeCell/Cell global (relies on serialization) | `Global` |
| `runtime-core/src/exchange/device.rs:152` | `GLOBAL` | UnsafeCell/Cell global (relies on serialization) | `Global` |
| `runtime-core/src/executable_backing.rs:148` | `EXECUTABLES` | UnsafeCell/Cell global (relies on serialization) | `GlobalBackingTable<ExecutableBacking>` |
| `runtime-core/src/executable_backing/source.rs:32` | `DIGESTS` | UnsafeCell/Cell global (relies on serialization) | `Global` |
| `runtime-core/src/fifo.rs:217` | `FIFO_TABLE` | UnsafeCell/Cell global (relies on serialization) | `GlobalFifoTable` |
| `runtime-core/src/image_build_determinism.rs:316` | `STATE` | UnsafeCell/Cell global (relies on serialization) | `Global` |
| `runtime-core/src/ipc.rs:1611` | `IPC_TABLE` | UnsafeCell/Cell global (relies on serialization) | `IpcTableCell` |
| `runtime-core/src/klogctl.rs:70` | `SYSLOG_CURSOR` | UnsafeCell/Cell global (relies on serialization) | `GlobalSyslogCursor` |
| `runtime-core/src/kmsg.rs:567` | `KMSG_RING` | UnsafeCell/Cell global (relies on serialization) | `GlobalKmsgRing` |
| `runtime-core/src/memory.rs:6419` | `SHARED_MAPPING_TABLE` | UnsafeCell/Cell global (relies on serialization) | `SharedMappingTableCell` |
| `runtime-core/src/memory.rs:6445` | `KERNEL_PROCESS_WRITES` | UnsafeCell/Cell global (relies on serialization) | `KernelProcessWriteLogCell` |
| `runtime-core/src/mouse.rs:65` | `GLOBAL` | UnsafeCell/Cell global (relies on serialization) | `GlobalMouseQueue` |
| `runtime-core/src/mqueue.rs:770` | `MQUEUE_TABLE` | UnsafeCell/Cell global (relies on serialization) | `MqueueTableCell` |
| `runtime-core/src/netif.rs:183` | `MACHINE_MAC` | UnsafeCell/Cell global (relies on serialization) | `MacCell` |
| `runtime-core/src/ofd.rs:34` | `IN_FLIGHT_OFD_REFS` | UnsafeCell/Cell global (relies on serialization) | `InFlightOfdRefs` |
| `runtime-core/src/ofd.rs:203` | `HOST_HANDLE_REFS` | UnsafeCell/Cell global (relies on serialization) | `HostHandleRefs` |
| `runtime-core/src/owned_resource.rs:30` | `NAMES` | UnsafeCell/Cell global (relies on serialization) | `Names` |
| `runtime-core/src/pipe.rs:2155` | `PIPE_TABLE` | UnsafeCell/Cell global (relies on serialization) | `GlobalPipeTable` |
| `runtime-core/src/private_mapping.rs:19` | `RELEASES` | UnsafeCell/Cell global (relies on serialization) | `Releases` |
| `runtime-core/src/process_table.rs:4172` | `GLOBAL_PROCESS_TABLE` | UnsafeCell/Cell global (relies on serialization) | `GlobalProcessTable` |
| `runtime-core/src/pshared.rs:434` | `PSHARED_TABLE` | UnsafeCell/Cell global (relies on serialization) | `PSharedTableCell` |
| `runtime-core/src/psync.rs:27` | `PSYNC` | UnsafeCell/Cell global (relies on serialization) | `Global` |
| `runtime-core/src/pty.rs:269` | `PTY_TABLE` | UnsafeCell/Cell global (relies on serialization) | `GlobalPtyTable` |
| `runtime-core/src/rootfs.rs:895` | `ROOTFS` | UnsafeCell/Cell global (relies on serialization) | `RootfsGlobal` |
| `runtime-core/src/sleepq.rs:38` | `SLEEPERS` | UnsafeCell/Cell global (relies on serialization) | `Table` |
| `runtime-core/src/socket.rs:49` | `HOST_NET_REFS` | UnsafeCell/Cell global (relies on serialization) | `HostNetRefs` |
| `runtime-core/src/socket.rs:278` | `UDP_ENDPOINTS` | UnsafeCell/Cell global (relies on serialization) | `UdpEndpointTable` |
| `runtime-core/src/socket.rs:444` | `UDP6_ENDPOINTS` | UnsafeCell/Cell global (relies on serialization) | `Udp6EndpointTable` |
| `runtime-core/src/socket.rs:562` | `TCP_BINDINGS` | UnsafeCell/Cell global (relies on serialization) | `TcpBindingTable` |
| `runtime-core/src/socket.rs:649` | `TCP6_BINDINGS` | UnsafeCell/Cell global (relies on serialization) | `Tcp6BindingTable` |
| `runtime-core/src/socket.rs:782` | `SOCKET_ENDPOINT_IDS` | UnsafeCell/Cell global (relies on serialization) | `GlobalSocketEndpointIds` |
| `runtime-core/src/socket.rs:1441` | `SHARED_LISTENER_BACKLOG_TABLE` | UnsafeCell/Cell global (relies on serialization) | `GlobalSharedBacklogTable` |
| `runtime-core/src/tmpfs.rs:727` | `TMPFS` | UnsafeCell/Cell global (relies on serialization) | `TmpfsGlobal` |
| `runtime-core/src/transfer.rs:343` | `TRANSFER_SCRATCH` | UnsafeCell/Cell global (relies on serialization) | `GlobalTransferScratch` |
| `runtime-core/src/unix_socket.rs:242` | `UNIX_SOCKET_REGISTRY` | UnsafeCell/Cell global (relies on serialization) | `GlobalUnixSocketRegistry` |
| `runtime-core/src/wait_park.rs:1124` | `PARKS` | UnsafeCell/Cell global (relies on serialization) | `ParksGlobal` |
| `runtime-core/src/wait_queue.rs:815` | `QUEUE` | UnsafeCell/Cell global (relies on serialization) | `WaitQueueGlobal` |
| `runtime-core/src/writeback_loss.rs:167` | `GLOBAL_WRITEBACK_LOSS_LOG` | UnsafeCell/Cell global (relies on serialization) | `GlobalWritebackLossLog` |
| `runtime-core/src/writeback_loss.rs:226` | `GLOBAL_PENDING_WRITEBACK_ERRORS` | UnsafeCell/Cell global (relies on serialization) | `GlobalPendingWritebackErrors` |
| `kernel/src/wasm_api/direct.rs:36` | `DOORBELL` | atomic | `AtomicU32` |
| `kernel/src/wasm_api/direct.rs:38` | `NEXT_THREAD_ID` | atomic | `AtomicU32` |
| `kernel/src/wasm_api/direct.rs:43` | `HOST_INTEREST` | atomic | `AtomicU32` |
| `runtime-core/src/clipboard.rs:48` | `CLIPBOARD_OWNER` | atomic | `AtomicI32` |
| `runtime-core/src/dri/kgpu/mod.rs:1876` | `DISPLAY_NOTED` | atomic | `core::sync::atomic::AtomicBool` |
| `runtime-core/src/dri/master.rs:18` | `LAST_MASTER_LEASE` | atomic | `AtomicU64` |
| `runtime-core/src/dri/mod.rs:27` | `VBLANK_SEQ` | atomic | `AtomicU64` |
| `runtime-core/src/dri/mod.rs:30` | `VBLANK_STAMP` | atomic | `AtomicU64` |
| `runtime-core/src/dri/mod.rs:33` | `VBLANK_WAKE` | atomic | `AtomicBool` |
| `runtime-core/src/dri/mod.rs:318` | `KMS_CRTC1_COMMITS` | atomic | `AtomicU64` |
| `runtime-core/src/dri/mod.rs:319` | `KMS_CRTC1_LAST_FLIP_US` | atomic | `AtomicU64` |
| `runtime-core/src/dri/mod.rs:320` | `KMS_CRTC1_LAST_FRAME_US` | atomic | `AtomicU64` |
| `runtime-core/src/epoll.rs:672` | `LAST_WAIT_TOKEN` | atomic | `core::sync::atomic::AtomicU64` |
| `runtime-core/src/exchange/streams.rs:106` | `ACTIVE` | atomic | `AtomicBool` |
| `runtime-core/src/exec_target.rs:742` | `NEXT` | atomic | `AtomicU64` |
| `runtime-core/src/framebuffer.rs:20` | `WIDTH` | atomic | `AtomicU32` |
| `runtime-core/src/framebuffer.rs:21` | `HEIGHT` | atomic | `AtomicU32` |
| `runtime-core/src/fs_changes.rs:11` | `ENABLED` | atomic | `AtomicBool` |
| `runtime-core/src/input/dispatch.rs:19` | `LAST_DELIVERY_EPOCH` | atomic | `AtomicU64` |
| `runtime-core/src/input/dispatch.rs:23` | `FRAME_OPEN` | atomic | `[AtomicBool; 2]` |
| `runtime-core/src/input/mod.rs:18` | `CANVAS_W` | atomic | `AtomicU32` |
| `runtime-core/src/input/mod.rs:19` | `CANVAS_H` | atomic | `AtomicU32` |
| `runtime-core/src/input/mod.rs:20` | `POINTER_X` | atomic | `AtomicI32` |
| `runtime-core/src/input/mod.rs:21` | `POINTER_Y` | atomic | `AtomicI32` |
| `runtime-core/src/input/mod.rs:73` | `KEYSTATE` | atomic | `[[AtomicU8; KEYSTATE_BYTES]; 2]` |
| `runtime-core/src/memory.rs:2702` | `PROOFS_VERIFIED` | atomic | `core::sync::atomic::AtomicU64` |
| `runtime-core/src/memory/change.rs:10` | `LAST_CHANGE` | atomic | `AtomicU64` |
| `runtime-core/src/memory_group.rs:22` | `LAST_GROUP_ID` | atomic | `AtomicU32` |
| `runtime-core/src/mouse.rs:50` | `MICE_OWNER` | atomic | `AtomicI32` |
| `runtime-core/src/ofd.rs:23` | `LAST_OFD_ID` | atomic | `AtomicU64` |
| `runtime-core/src/ofd.rs:108` | `ORPHANED_OFD_LOCK_CHECK` | atomic | `core::sync::atomic::AtomicBool` |
| `runtime-core/src/owned_resource.rs:102` | `LAST_TOKEN` | atomic | `AtomicU32` |
| `runtime-core/src/process_table.rs:60` | `FB0_OWNER` | atomic | `AtomicI32` |
| `runtime-core/src/rootfs.rs:896` | `KIFS_JOURNAL_COMPACTION_REQUEST` | atomic | `AtomicBool` |
| `runtime-core/src/rootfs.rs:1642` | `PERSISTENCE_RECOVERY_PRISTINE` | atomic | `AtomicBool` |
| `runtime-core/src/rootfs.rs:2283` | `HOST_ROOT_HANDLE` | atomic | `AtomicI64` |
| `runtime-core/src/rootfs.rs:2525` | `ROOTFS_ENABLED` | atomic | `AtomicBool` |
| `runtime-core/src/rootfs.rs:2529` | `STAT_CERTIFICATION_SUPPORTED` | atomic | `AtomicBool` |
| `runtime-core/src/rootfs.rs:2553` | `ROOTFS_NOSUID` | atomic | `AtomicBool` |
| `runtime-core/src/rootfs.rs:2567` | `ROOTFS_NOW_SEC` | atomic | `AtomicU64` |
| `runtime-core/src/rootfs.rs:2568` | `ROOTFS_NOW_NSEC` | atomic | `AtomicU32` |
| `runtime-core/src/rootfs.rs:21232` | `STAT_ROUTE` | atomic | `AtomicU64` |
| `runtime-core/src/syscalls.rs:21171` | `ONLINE_CPUS` | atomic | `core::sync::atomic::AtomicU32` |
| `runtime-core/src/tmpfs.rs:784` | `TMPFS_ENABLED` | atomic | `AtomicBool` |
| `runtime-core/src/tmpfs.rs:801` | `TMPFS_NOW_SEC` | atomic | `AtomicU64` |
| `runtime-core/src/tmpfs.rs:802` | `TMPFS_NOW_NSEC` | atomic | `AtomicU32` |
| `runtime-core/src/vfs_events.rs:22` | `ACTIVE` | atomic | `AtomicBool` |
| `runtime-core/src/vfs_events.rs:27` | `NEXT_DIRECTORY_VERSION` | atomic | `AtomicU64` |
| `runtime-core/src/epoll.rs:32` | `INDEX_MEMORY` | budget counter (atomics inside) | `crate::metadata_budget::MetadataBudget` |
| `runtime-core/src/io_buffer.rs:10` | `IO_MEMORY` | budget counter (atomics inside) | `MetadataBudget` |
| `runtime-core/src/io_buffer.rs:11` | `WRITEBACK_MEMORY` | budget counter (atomics inside) | `MetadataBudget` |
| `runtime-core/src/metadata_budget.rs:7` | `FILESYSTEM_ADMISSION` | budget counter (atomics inside) | `AdmissionTracker` |
| `runtime-core/src/metadata_budget.rs:8` | `ROOTFS_METADATA` | budget counter (atomics inside) | `MetadataBudget` |
| `runtime-core/src/prepared_map.rs:14` | `JOURNAL_STATE_MEMORY` | budget counter (atomics inside) | `MetadataBudget` |
| `runtime-core/src/prepared_map.rs:15` | `JOURNAL_WRITEBACK_MEMORY` | budget counter (atomics inside) | `MetadataBudget` |
| `runtime-core/src/vfs_events.rs:28` | `DIRECTORY_INDEX_BUDGET` | budget counter (atomics inside) | `MetadataBudget` |
| `runtime-core/src/crc32c.rs:33` | `TABLES` | immutable table | `[[u32; 256]; 16]` |
| `kernel/src/wasm_api.rs:3232` | `INSPECTION_DIRECTORY` | lock (spin/Mutex) | `spin::Mutex<crate::IoBuffer<u8>>` |
| `kernel/src/wasm_api.rs:3233` | `INSPECTION_URLS` | lock (spin/Mutex) | `spin::Mutex<crate::IoBuffer<u8>>` |
| `runtime-core/src/audio.rs:221` | `MIXER` | lock (spin/Mutex) | `spin::Mutex<Option<Mixer>>` |
| `runtime-core/src/descriptor_backing.rs:436` | `EPOLLS` | lock (spin/Mutex) | `spin::Mutex<Option<crate::epoll::Table>>` |
| `runtime-core/src/exchange/streams.rs:96` | `STREAMS` | lock (spin/Mutex) | `Locked<BTreeMap<usize, Stream>>` |
| `runtime-core/src/exchange/streams.rs:103` | `WATCH` | lock (spin/Mutex) | `Locked<Watch>` |
| `runtime-core/src/fs_changes.rs:12` | `STATE` | lock (spin/Mutex) | `spin::Mutex<Changes>` |
| `runtime-core/src/resolved.rs:132` | `RESOLVER` | lock (spin/Mutex) | `Mutex<Resolver>` |
| `runtime-core/src/rootfs.rs:1635` | `PERSISTENT_ROOTFS` | lock (spin/Mutex) | `Mutex<Option<PersistentMount>>` |
| `runtime-core/src/rootfs.rs:1641` | `PREPARED_PERSISTENCE` | lock (spin/Mutex) | `Mutex<Option<PreparedPersistence>>` |
| `runtime-core/src/rootfs_image.rs:38` | `IMAGE` | lock (spin/Mutex) | `Mutex<Option<VerifiedImage<PhysicalSource>>>` |
| `runtime-core/src/syscalls/stat_lease.rs:76` | `STATE` | lock (spin/Mutex) | `Mutex<State>` |
| `runtime-core/src/syscalls/stat_result_cache.rs:192` | `RESULTS` | lock (spin/Mutex) | `Mutex<Cache>` |
| `runtime-core/src/vfs_events.rs:23` | `WATCHES` | lock (spin/Mutex) | `spin::Mutex<WatchList>` |
| `kernel/src/lib.rs:113` | `ALLOC` | other | `KernelAllocator` |
| `kernel/src/wasm_api/direct.rs:32` | `BKL` | other (the prototype's big kernel lock) | `KernelLock` |
| `runtime-core/src/audio.rs:145` | `TRANSPORT` | other | `SharedTransport` |
| `runtime-core/src/exchange/outputs.rs:54` | `PUBLISHED` | other | `Published` |
| `runtime-core/src/pipe.rs:359` | `DEFERRED_IN_FLIGHT_RELEASES` | other | `DeferredInFlightReleases` |
| `runtime-core/src/rootfs.rs:2199` | `FOREIGN_MOUNTS` | other | `ForeignMounts` |
| `runtime-core/src/rootfs.rs:2275` | `MOUNT_ROOTS` | other | `MountRoots` |
| `runtime-core/src/rootfs.rs:7475` | `EXPORT_CACHE` | other | `ExportCache` |
| `runtime-core/src/rootfs.rs:8373` | `IMAGE_EXPORT_CACHE` | other | `ImageExportCache` |
| `runtime-core/src/test_fixtures.rs:45` | `BYTES` | other | `OnceLock<Vec<u8>>` |
| `runtime-core/src/test_fixtures.rs:55` | `BYTES` | other | `OnceLock<Vec<u8>>` |
| `runtime-core/src/wakeup.rs:52` | `WAKEUP_BUFFER` | other | `WakeupBuffer` |
