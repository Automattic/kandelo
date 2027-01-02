# In-thread kernel

Normally every Kandelo system call travels from the calling process Worker to
the kernel Worker and back. The in-thread kernel lets a process Worker run some
system calls itself, in its own instance of the kernel module on the shared
kernel memory. A call it cannot run there falls back to the channel path
unchanged. The same instance runs the program's side of `fork`
([The program's side of fork](#the-programs-side-of-fork)).

It is on by default for wasm32 programs on both JavaScript hosts. The kernel
side is the `direct-entry` cargo feature of `crates/kernel` (which enables the
`runtime-core` feature of the same name), a default feature, so shipped
kernels have it; an embedder that does not run guests on several threads may
build without it. `lock-order` adds the lock-order checker described below.
The host option `directSyscalls: false` turns the path off for system calls.
Every SDK program
uses it with no change to the program: the program hands
each request to the host's syscall submit module, which decides how it
travels (see [The submit module](#the-submit-module)).

The kernel side is `crates/kernel/src/wasm_api/direct.rs`,
`crates/runtime-core/src/kernel_sync/` and `crates/runtime-core/src/sleepq.rs`;
the submit module is `crates/syscall-submit`; the host side is
`host/src/direct/`, `host/src/program/syscall-submit.ts`, the Worker supervisor
(`host/src/supervisor/supervisor.ts` and its adapter and entries) and the
in-thread kernel parts of `host/src/kernel/driver.ts`,
`host/src/kernel/entry-gate.ts` and `host/src/kernel/instance.ts`.

## Request path

libc marshals the request into the process's own channel exactly as for the
channel path and calls its `kandelo.syscall-submit.v2` import. For a syscall
the in-thread kernel may run, the host's submit module calls the
`kernel_direct_syscall` export of the Worker's kernel instance:

1. The entry copies the 72-byte channel header (and a marshalled record, if
   the call has one) from process memory into the thread's kernel scratch.
   A record for a call that must keep raw arguments
   (`crates/shared/src/host_raw_syscalls.rs`) goes to the channel unread,
   which answers it with `EINVAL`. A record is judged by the arguments in
   it, not by those in the header, since they are the ones that run.
2. It takes the kernel lock and switches to the shared kernel stack.
3. It checks eligibility (below). An ineligible call returns
   `DIRECT_FALLBACK` before any side effect, and the submit module sends the
   same request on the channel.
4. It runs the request through the dispatcher the channel path uses
   (`dispatch_request`), with its copy of the arguments or of the record.
5. Before releasing the lock it applies exit signals, dequeues one caught
   signal into the thread's signal area, and rings the doorbell if the kernel
   Worker must act (see [Exits and the doorbell](#exits-and-the-doorbell)).
6. Back on its own stack, without the lock, it copies the result (and any
   record and signal) into the process's channel.

The program then unmarshals the result and delivers a signal as it does after
a channel call.

## The submit module

Programs do not choose between the in-thread kernel and the channel. libc
writes the request into the channel and calls one import,
`kandelo.syscall-submit.v2` ([program extensions](program-extensions.md)).
When it returns, the result is in the channel, whichever way it got there.

The host supplies that import from the syscall submit module
(`crates/syscall-submit`), a small Wasm module the kernel carries and the
kernel Worker hands to every process and pthread Worker. Each Worker
instantiates it on its program's memory and passes the program one of its
exports, chosen from two facts fixed for the Worker's life: whether it has an
in-thread kernel, and whether its engine needs heap safepoints. The module
keeps no state of its own in the program's memory, and it never calls program
code, so to fork instrumentation it is a leaf import like any other.

With an in-thread kernel, the module offers the kernel only the syscalls the
direct entry may run, and handles its answer:

| Answer | Meaning |
|---|---|
| `DIRECT_DONE` | The result is in the channel; skip the channel round trip. |
| `DIRECT_FALLBACK` | Not run, no side effect: send the request on the channel. |
| `DIRECT_EXITED` | The call ended the process; park until the Worker is retired. |

The offered syscalls and the answers are defined once, in
`kandelo_shared::direct_entry`; the submit module and the kernel read the
same constant, and `cargo xtask dump-abi` projects the answers into
`host/src/generated/abi.ts`. Because the list lives in the module, a Worker
whose program never makes an eligible call attaches a kernel instance only if
its side of `fork` needs one.

A program in a shared-memory group has virtual addresses, so this module
cannot serve it. Its Worker gets `host/src/direct/groupsubmit.wat` instead,
which does the same for an offered syscall: it reads the number through the
group's page tables and calls the in-thread kernel, all in Wasm. It also polls
the replica's checkpoint before the call and before the program continues, as
the JavaScript guard around a grouped program's other imports does. A request
it does not run in-thread goes to the host's channel submit
(`host/src/program/syscall-submit.ts`), in JavaScript.

Programs linked before the extension existed keep the glue they were built
with and always use the channel.

## Which calls run in the process Worker

| Syscall | Runs directly when |
|---|---|
| `getpid`, `getppid`, `gettid`, `getpgid`, `getpgrp`, `getsid`, `getuid`, `geteuid`, `getgid`, `getegid`, `umask`, `uname`, `prctl`, `set_tid_address`, `dup`, `fchdir`, `pipe`, `pipe2`, `sched_yield` | always |
| `clock_gettime` | `CLOCK_REALTIME` or `CLOCK_MONOTONIC`; CPU clocks are host-accounted |
| `open`, `openat`, `stat`, `lstat`, `fstatat`, `statx`, `getcwd`, `chdir`, `readlink`, `readlinkat`, `realpath`, `access`, `faccessat`, `faccessat2` | always, but an open that must wait (a FIFO with no peer yet) goes to the kernel Worker, which parks it. So does an open of a device the host provides ([Devices](#devices)), of a file in a host directory to append to it ([Host directories](#host-directories)), and of `/proc/self/fd/N` or `/proc/self/exe` where the host holds the file. So does an open that may create or truncate a file on the disk of a saved computer |
| `mkdir`, `rmdir`, `unlink`, `rename`, `link`, `symlink`, `chmod`, `chown`, `lchown`, their `at` forms, and `utimensat` | the path, or both, name entries of host directories, and no named pipe or bound socket. On a computer that is not saved, `mkdir`, `rmdir`, `unlink` and their `at` forms run here for the rootfs, too. The kernel Worker changes everything else |
| `ftruncate`, `fchmod`, `fchown` | the descriptor is a file in a host directory |
| `read`, `write`, `readv`, `writev` | the descriptor is a tmpfs file whose bytes are in kernel memory (not a host-backed exchange file or group storage), a kernel pipe, an eventfd, or a connected stream socket (next row), or a file in a host directory unless a write appends ([Host directories](#host-directories)); `read` and `readv` also for a rootfs file (below), and `write` and `writev` for one of a computer that is not saved |
| `send`, `recv`, `sendto`, `recvfrom`, `sendmsg`, `recvmsg` | the descriptor is a connected stream socket (`AF_UNIX` or TCP), the call has no address, and it neither passes descriptors nor could receive one ([Passing descriptors](#passing-descriptors)). Datagram sockets use the channel: a datagram's arrival pushes no wake record that names its reader. A TCP connection with a peer outside the computer has kernel pipes too, so receiving on it runs here. Sending uses the channel, because the kernel Worker then takes the bytes and hands them to the host in one entry |
| `copy_file_range` | the computer is not saved, both descriptors are rootfs files or such tmpfs files, each with a description of its own, and the call has no offsets |
| `pread`, `pwrite` | the descriptor is such a tmpfs file, or a file in a host directory unless a write appends; `pread` also for a rootfs file, and `pwrite` for one of a computer that is not saved |
| `fstat`, `lseek` | the descriptor is such a tmpfs file, a file in a host directory, a rootfs file, or a tmpfs or rootfs directory; `fstat` also on a pipe with no name, an eventfd or a stream socket |
| `getdents64` | the descriptor is a tmpfs or rootfs directory. Directories of `/proc`, `/dev` and `/sys`, and host directories, use the channel |
| `poll`, `ppoll`, `select`, `pselect`, `epoll_pwait` (musl's `epoll_wait` too) | the call has no signal mask and every descriptor it watches is kernel state ([Waiting for readiness](#waiting-for-readiness)). If one needs the host, the whole call uses the channel. |
| `accept`, `accept4` | the descriptor is a listening stream socket. A connection from outside the computer is accepted here too; the kernel Worker queued it |
| `ioctl` | the request is `TIOCGWINSZ` (which `isatty` uses), `TCGETS`, `TIOCGPGRP`, `FIONBIO`, `FIOCLEX` or `FIONCLEX`, and the descriptor is not a sound stream |
| `epoll_create`, `epoll_create1`, `epoll_ctl` | always to create a set or remove a registration; to add or change one, when the target is kernel state as for `poll`. The kernel Worker must start watching any other for a thread it has parked on the set |
| `setsockopt`, `getsockopt`, `getsockname`, `getpeername` | the descriptor is a socket with no host connection |
| `shutdown` | the descriptor is a stream socket that `close` would run here for |
| `close` | the descriptor is such a tmpfs file, a kernel pipe, an eventfd, a connected stream socket with no passed descriptors queued in either direction, a rootfs file, or a tmpfs or rootfs directory. So does one that names nothing, and one of a description that another descriptor of the process still names. The last close of an unlinked file or directory frees its blocks, whose list can be in host storage, so it uses the channel |
| `dup2`, `dup3` | closing what the new descriptor names now would run here |
| `mmap`, `munmap`, `mprotect`, `brk` | the process is in no memory group and has no `MAP_SHARED` mapping, and the call stays within the memory the process already has: a private anonymous `mmap` without `MAP_FIXED` whose address lies inside it, a `munmap` of such mappings only, a `brk` query or a break inside it, an `mprotect` that keeps read and write access. The Worker clears a new mapping after it releases the kernel lock. Growing the memory uses the channel, since the kernel Worker keeps views of it. So do the buffers `fork` maps for its own use, which hold signals back |
| `futex` | `FUTEX_WAIT`, `FUTEX_WAKE`, `FUTEX_REQUEUE`, `FUTEX_CMP_REQUEUE`, `FUTEX_WAIT_BITSET` or `FUTEX_WAKE_BITSET`; wake-op, and a requeue whose second address the channel's host would reject, use the channel |
| `fcntl` (`F_GETLK`, `F_SETLK`, `F_SETLKW` and their `F_OFD_` forms), `flock` | the descriptor is a regular file or directory of any backing whose lock identity open recorded, or a memfd. The lock table is kernel state, so only two cases use the channel: a `SEEK_END` range where `fstat` would (the size is in host storage), and a blocking request that conflicts on a descriptor whose `close` would (below). `F_GETFD`, `F_SETFD`, `F_GETFL`, `F_SETFL`, `F_DUPFD`, `F_DUPFD_CLOEXEC` and `F_DUPFD_CLOFORK` run here on any descriptor. Other `fcntl` commands, and locks on devices, procfs and synthetic files, use the channel |
| `sigprocmask`, `sigaction` | no signal is pending for the thread or its process, blocked or not, so no mask or action makes one deliverable and the call takes no signal action |
| `nanosleep`, `clock_nanosleep` | the thread is in no shared-memory group; a request or `rem` address the channel's host would reject uses the channel |

`clock_gettime`, `fstat`, `sigprocmask`, `readlink`, `realpath` and the path calls that
return a `struct stat` run directly only when the program sends them as a record, which
carries their buffers in the channel ([`channel_record.rs`](../crates/shared/src/channel_record.rs)).
libc always does. The Go runtime does for `clock_gettime` and `fstat`. Its
other calls of this kind, such as the `fstatat` behind `os.Stat` and
`os.Lstat`, pass raw addresses and use the channel.

A call from a thread of a process image that `exec` replaced always falls
back: the channel path answers it with the exec retirement marker, which ends
the thread. Each descriptor records the image (`exec_generation`) its thread
belongs to.

Every call also requires that the process is running (not stopped), that
its `MAP_SHARED` mappings, if any, are all anonymous (below), that it has no
attached SysV segment, and that no file has a shared file-backed mapping
anywhere in the computer. Ordinary processes have separate linear memories, so
memory they share is a copy in each, and the copies are made to agree at every
syscall boundary ([shared mapping
coherence](architecture.md#shared-mapping-coherence)). For files and SysV
segments only the kernel Worker can do that. A group's own shared mappings are
exempt (below).

### Anonymous shared memory

Processes have separate memories, so an anonymous `MAP_SHARED` region, as
php-fpm and nginx use for their workers' status, is a copy in each. The
copies are reconciled at syscall boundaries
([Shared mapping coherence](architecture.md#shared-mapping-coherence)). On
the channel the kernel Worker does that. In a process Worker the call does it
itself (`sync_shared_memory`): it publishes the process's stores to the
kernel's copy and imports its peers'. That touches only this process's memory
and the kernel's.

It happens before the call releases the kernel lock, whether the call returns
or goes to sleep. Whatever a peer learns from the call (a pipe byte, a futex
wake, a released file lock) becomes visible with the lock, so the peer finds
every store made before it. A call that sleeps imports again when it ends.

Each boundary compares the process's whole region with what it last saw, so a
call costs a few microseconds more for a 64 KiB region, and proportionally
more for larger ones, on either path.

### Files behind the page cache

The bytes and metadata of a rootfs file may be in host storage: the boot
image, or the disk of a saved computer. Only the kernel Worker has
its handles. The kernel keeps recently read 64 KiB pages of that storage in
its own memory (`crates/runtime-core/src/page_cache.rs`), which every Worker's
instance shares, and a call runs in the process Worker when they hold all it
needs.

A call that needs another page is refused when it asks for storage
(`refuse_worker_only_import`). The entry then returns `DIRECT_FALLBACK`, and
the kernel Worker runs the call from the start and caches the page. So only
calls that change nothing before they read storage are tried here; the table
sends the others to the channel at once. A computer that is not saved keeps its
changes in kernel memory, and a refused edit there changes nothing, so its
writes and removals are tried here too. The kernel lock is held throughout,
so no page is dropped under a call. A read of several pages needs them all: a
file read never returns short because part of it was not cached.

| File | `read` and `pread` |
|---|---|
| Unchanged file of the boot image | here, when cached |
| File on a saved computer's disk, unsynced changes included | here, when cached |
| File changed or created on a computer that is not saved | here; what changed is in kernel memory |
| File or archive member still to be downloaded | channel, until the kernel holds all of it |
| File on a host-backed mount | channel |

- The cache takes at most 32 MiB for the whole computer, a quarter of the
  kernel's I/O limit. A kernel with less than the default memory maximum, as
  on iOS, gives it a sixteenth, about 6 MiB there. It grows as pages are read, adds nothing to
  the kernel memory's declared maximum, and ends with the kernel memory. No
  process owns any of it.
- Each mounted volume is a separate source of pages, so pages of a volume
  that compaction replaced never answer reads of its successor.
- Loading a program, exporting and compacting read cached pages but add none.
- KIFS checks the CRC32C of each block from the volume on every read, cached
  or not.

A thread in a shared-memory group runs calls here too, under the same rules
except as follows. Membership is fixed for a thread's image, so the kernel
records it once, when it creates the descriptor.

- Its guest addresses are virtual. Its in-thread kernel's `host_proc_*`
  imports translate them through the group's page tables, with the read and
  write checks the kernel Worker applies to the same process: both use the
  translator in `crates/shared/src/group_access.rs`. The page tables cannot
  change under a copy. The kernel changes a live entry only while every
  thread of the image is paused, and a thread acknowledges a pause only at a
  checkpoint, never during a call. The request is answered before it is
  published, so the kernel Worker never sees it.
- `MAP_SHARED` mappings of its own group do not send its calls to the
  channel. Every member's page table names the same physical frames, so a
  store is visible to the others at once and there is nothing to make agree;
  the kernel Worker does no coherence step for them either. That covers
  anonymous mappings, tmpfs files, memfds and graphics buffers, and read-only
  mappings of rootfs files, which nothing can write while they are mapped
  (`MemoryManager::needs_shared_mapping_step`). Once a tmpfs file or memfd is
  mapped this way its bytes are in group storage, so reads, writes, `fstat`,
  `lseek` and `close` on it use the channel. A rootfs file keeps its bytes and
  is read as any other. An ordinary process's shared file mapping
  elsewhere in the computer still sends every call to the channel.
- It runs a call here only while its channel is idle: no call captured there
  and no caught signal held for its completion. The call then hands libc a
  caught signal itself, with the dequeue the channel's completion uses.
- It never sleeps here. A thread asleep in the kernel would not acknowledge
  its image's all-thread pause, which waits for every thread's checkpoint.
  Its futex waits and sleeps take the channel; a blocking pipe or socket
  transfer that would wait falls back with nothing transferred, and a `poll`
  or `epoll_wait` with nothing ready falls back with nothing consumed; a
  blocking lock request runs here only when nothing conflicts now.

`fork`, `vfork`, `exec`, `clone` and `posix_spawn` always use the channel.

`sched_yield` returns 0 at once here, as the kernel Worker's handler does.
POSIX makes it a scheduling hint, and macOS, Linux and the BSDs return from
it at once when no other thread is ready to run on that CPU. Each Kandelo
thread is its own host Worker, which the host's scheduler already shares
with every other runnable thread, and WebAssembly has no way to give up a
host thread's CPU short of sleeping, so there is nothing more for the call
to do. On the channel the round trip to the kernel Worker took 20-35 µs,
which spin-wait loops (`while (!ready) sched_yield();`, as gnulib's lock
tests and many lock-free programs write them) paid on every turn. A
direct `sched_yield` still takes the kernel lock, so a caught signal is
delivered when it returns, a default action ends the process, and a
stopped process or a thread of a replaced image falls back to the channel,
as for every other direct call.

### Host directories

A host directory can be mounted at `/` or below it, as the Homebrew image
mounts `/usr/local`. Node offers its file system to every Worker of its
process, so a process Worker looks names up there itself: it serves the
kernel's lookup imports (`host_fstatat`, `host_lstat_components`,
`host_readlinkat`, and `host_openat` for a directory on the way to a name)
with `host/src/direct/host-lookup-imports.ts`. The kernel resolves the path
as it does everywhere, and lays what guests set on the file over the host's
answer.

The Worker also creates, renames, links and removes entries there and sets
their modes and times, with the same code as the kernel Worker's host side
(`host/src/vfs/host-changes.ts`). What guests set stays in kernel memory. The
kernel first resolves the path or paths, then decides whether the call goes on
in the thread, before it changes anything (`begin_entry_change` in
`crates/runtime-core/src/syscalls.rs`).

And the Worker opens files there, and reads, writes, `fstat`s, truncates and
closes open ones. It can because file descriptors in Node belong to the
process: any Worker may use one that another opened. Which descriptor a
kernel handle means is in a table in shared memory
(`host/src/vfs/host-file-table.ts`), which every Worker of the computer and
the kernel Worker add to and read.

- An open to append is left to the kernel Worker, and a write that appends
  uses the channel. The kernel Worker's host side has a second descriptor for
  it, with which the native system appends in one step.
- While any of these files is mapped with `MAP_SHARED`, every call that reads,
  writes or truncates a file goes to the kernel Worker, which brings the
  mapping's changes to the file first.
  mapping's changes to the file first.
- Any program Worker may close a file that a program Worker opened. Node
  normally closes a Worker's descriptors when it ends and warns when it
  closes another's, so program Workers and the supervisor that starts them
  are created with `trackUnmanagedFds: false`; a Worker cannot opt out if the
  one that starts it has not. The kernel Worker keeps Node's checks: it alone
  closes what it opened, and to close a program's file, as when a program
  exits, it asks the main thread.
- When the computer ends, the main thread closes what is left in the table.

A Worker that cannot do one of these answers `ENOSYS` before it does
anything, and the kernel leaves the call to the kernel Worker (`in_host_directory`
in `crates/kernel/src/wasm_api.rs`). The Node host gives a Worker the mounts
and the table it may use (`HostFiles.lookupRoots` and `openFiles`); browsers
mount no host directory.

On an M-series Mac under load, `lstat` of a file three directories below a
mount took 22 µs, and 74 µs on the channel; of a name that is not there,
12 and 52 µs. Names outside the mount took 1.2 µs, and 30 µs while any mount
sent every path to the channel. Opening and closing a file took 27 µs, and
about 196 µs on the channel; `fstat` 2.5 and 46 µs; and 4 KiB of `pread` 2.5
and 61 µs, of `pwrite` 4.4 and 64 µs. Creating a file and closing it took
139 µs, and 631 µs on the channel; `rename` 164 and 395 µs; `unlink` 79 and
195 µs; `chmod` 61 and 239 µs; `utimensat` 52 and 261 µs; and `mkdir` 72 and
281 µs.

### Devices

The display, sound, input, clipboard and console devices belong to the kernel
Worker: only it talks to the host about them. `VirtualDevice::belongs_to_host`
says which devices these are, and a new device must be classified there. Every
call on a descriptor for one uses the channel. An `open` is different only in
that its path has to be resolved before the kernel knows it names a device (it
may be relative, or a symlink). As soon as it does, and before the open claims
or creates anything, the program's instance sends the call to the kernel
Worker. Devices that are kernel state alone, such as `/dev/null`, open in the
program's Worker.

### Passing descriptors

A call that passes descriptors over a Unix socket (`SCM_RIGHTS`), or could
receive one, uses the channel. Sending and installing descriptors is kernel
state, but discarding them is not always: a `read` or `recv` that crosses a
passed descriptor, a control buffer too short for it, and the last close of a
socket that still holds one each release the description, and that release
can be the last close of a host file, a device or a network socket, whose
storage only the kernel Worker's host side reaches. Which of these happens is
known only once the bytes and descriptors have left the queue, when the call
can no longer fall back. So:

- `sendmsg` with any control data uses the channel;
- a receive on a socket whose incoming queue holds any descriptor uses the
  channel, which leaves the queue as it was;
- a receiver asleep in its Worker that a message with a descriptor wakes
  goes to the channel with nothing taken from the queue;
- `close` uses the channel while either direction holds one.

A program that offers a control buffer on every `recvmsg`, as Wayland and
D-Bus clients do, still runs in its Worker for the messages that carry no
descriptor.

## The kernel lock

One lock serializes every kernel entry from every instance: the kernel
Worker's and each process Worker's (`KernelLock`, `kernel_sync/mod.rs`).

- The lock word names its holder, as a priority-inheritance futex word does
  (Linux `FUTEX_LOCK_PI`, the BSDs' `umtx` mutexes): 0 while free, otherwise
  the holder's id with bit 31 (`WAITERS`) set once a thread may be asleep on
  it. A Worker's id is its owner id (below), and the kernel Worker's is 1.
  Taking the lock is one compare-exchange from 0 to the taker's id, so the
  word names the holder from the instant it takes the lock until the swap
  that releases it, and a host can always tell whether a Worker that went
  away held it. A depth, read and written only by the holder, makes the lock
  recursive.
- A waiter spins (`DEFAULT_SPINS`, 2000 iterations) before it sets
  `WAITERS` and sleeps on exactly the value it saw, with
  `memory.atomic.wait32`. Kernel critical sections are a few microseconds,
  and no holder sleeps while holding the lock.
- A release changes the word from the holder's value to 0 and, when
  `WAITERS` was set, wakes every sleeper, not one. The host also waits on the lock word without taking the
  lock (the Worker supervisor watches it before terminating a Worker), and a
  single wake that reached such an observer would leave the real sleepers
  asleep on a free lock. Each woken sleeper that does not win marks the word
  again and sleeps.
- Before such an observer waits, `kernel_direct_bkl_prepare_wait` sets
  `WAITERS` on a held word and returns the value to wait on, so the release
  wakes the observer at once; it needs no timeout.
- A thread that must block releases every level, sleeps on its wake word
  (below) and takes the lock back at the same depth.

With the `lock-order` feature, every lock class records the order in which
classes are taken, in the style of FreeBSD's `WITNESS` and Linux's `lockdep`,
and an inversion traps. With one lock it checks only recursion bookkeeping; it
exists so the first lock split is checked from the start.

## Per-thread state

A process Worker's instance creates its thread descriptor itself
(`kernel_direct_self_attach`) the first time it needs to run a call. Until it
has a stack of its own it runs on a 32 KiB boot stack, which one attaching
instance at a time borrows under a boot-area word. The word holds the owner id
of the Worker that has the area, or 0.

| | Size |
|---|---|
| Kernel stack per thread | 4 KiB (the host may ask for more) |
| Kernel scratch per thread | 8 KiB: the channel header plus a staged path or record; larger requests fall back |
| State of a thread's forks | 32 KiB, its stack included, made at the first call that needs it |
| Shared lock-held stack | 1 MiB, one for the whole computer |
| Boot stack | 32 KiB, one for the whole computer |

Everything that runs with the lock held runs on the shared stack, which is
safe because only the lock holder runs kernel code there and no step sleeps
on it. A blocking step returns to the thread's own stack first. The shared
stack is allocated on the kernel heap at the first attach, so untouched pages
stay non-resident, and it is as large as the kernel Worker's own stack.

Each descriptor belongs to one Worker, named by the host with an owner id:
the process Worker and each pthread Worker of a process generation (a pid and
its process memory) has its own, and each Worker has one descriptor. The
owner id is also the thread's kernel lock identity, so ids run from 2 to
2^31 - 1. `kernel_direct_release_owner` frees an owner's descriptor once the
host has retired that Worker.

## Sleeping and wakeups

A transfer on a kernel pipe, an eventfd or a connected stream socket that
would block, on a blocking descriptor and without `MSG_DONTWAIT`, sleeps in
the kernel rather than falling back. Such a socket's two directions are
kernel pipes, whether it is a Unix socket or TCP to a peer inside or outside
the computer (`SocketInfo::stream_pipes`), so its sleepers wait on the pipe of
their direction. An `accept` with no connection queued sleeps the same
way, on the accept token of its listener, which every connection queued there
wakes. A transfer or `accept` on a socket with a timeout for its direction
(`SO_RCVTIMEO`, `SO_SNDTIMEO`) times itself, as a readiness wait does
([below](#waiting-for-readiness)): its deadline is set when it first sleeps,
and once it has passed a last look answers `EAGAIN`. A caught signal ends
such a call with `EINTR` whatever `SA_RESTART` says, and a process stopped
past the deadline reports it when continued.

1. The first attempt returns the kernel's internal `EAGAIN`. The entry takes
   the blocking-retry token (the authority the host takes for a parked channel
   request), registers the thread on the wait channel of the pipe or eventfd
   in `sleepq`, arms its wake word, and releases the lock.
2. It sleeps on the wake word with `memory.atomic.wait32`. Every wait on the
   wake word or the lock word goes through `KernelFutex`, which bounds it as
   the submit module bounds a channel wait: on JavaScriptCore a thread
   blocked in Wasm calls the host's heap safepoint (`host_heap_safepoint`)
   every 100 ms, so a garbage collection its VM began can finish
   ([`JSC-BLOCKED-WAIT-GC-STARVATION`](../tests/runtime-workarounds/JSC-BLOCKED-WAIT-GC-STARVATION/entry.md),
   suspected). Other engines answer the first timeout with an unbounded wait.
3. Every pipe readiness change goes through `wakeup::push`, which also
   wakes matching sleepers. Every change to an
   eventfd's counter that a reader or writer can observe, a DRM sync object's
   signal included, goes through `wakeup::push_eventfd_changed`, which wakes
   that eventfd's sleepers. Generating any signal wakes every sleeper in the
   computer, and each re-checks its own state; signals are rare enough that
   this is cheaper than finding the target's sleepers.
4. The sleeper takes the lock again and replays the request with its retry
   token. A pending signal returns `EINTR`, and libc runs the handler, whose
   `rt_sigreturn` lets the kernel apply `SA_RESTART` as after a channel
   `EINTR`. A cancellation request
   with wake authority does the same. A process that stopped or gained a
   shared file mapping while asleep goes back to the channel path, as does a
   receive that now meets a passed descriptor; nothing was transferred yet.
5. The retry token pins the description the call named, as it does for a
   parked channel request. Another thread that closes the descriptor, or
   reuses its number, does not redirect the sleeper: it acts on the pinned
   description. Such a call cannot go back to the channel, where its number
   would fail or name another file, so it finishes in the Worker: a stopped
   process's thread sleeps on until it is continued, and any other reason to
   fall back is passed over for that one call.

Arming the wake word while still holding the lock, before deciding to sleep,
is what prevents lost wakeups.

### Waiting for readiness

`poll`, `ppoll`, `select`, `pselect` and `epoll_wait` run here when a change to any descriptor
they watch is a kernel event that wakes its sleepers:

- `poll` accepts kernel pipes, eventfds, connected and listening stream
  sockets (below), tmpfs and rootfs files (always ready), negative numbers
  and unused numbers. An array larger than the thread's scratch (about 1000
  entries) uses the channel.
- `select` and `pselect` accept the same descriptors. The kernel replaces the
  sets it is given even when nothing is ready, so the thread keeps the
  originals in its scratch and gives each look a fresh copy. Sets for more
  than about 10,000 descriptors use the channel.
- An epoll instance qualifies while everything registered in it is a kernel
  pipe, an eventfd or such a stream socket. Each registration records that
  when it is made, and the instance counts the ones that do not qualify, so
  the check does not walk the set. Timers, signalfds, terminals, datagram
  sockets and nested epoll instances do not qualify.
- A stream socket qualifies while its readiness is that of kernel pipes or of
  an accept queue: every Unix one, a TCP listener and a TCP connection. The
  kernel Worker writes an outside peer's bytes to the pipe, which wakes the
  waiter like any other write. A TCP socket added to an epoll set before it is
  connected does not qualify until it is removed and added again.

The first look runs under the kernel lock. If it finds nothing, the thread
registers its one wake word on every source before it releases the lock: the
pipes, eventfds and accept tokens a `poll` or `select` watches, or the epoll instance,
which every registered description already notifies and which records that it
has a waiter. A change made after the look therefore finds the word armed.
Each wake looks again at everything. A `poll` or `select` also wakes when its
process closes a descriptor, because it names descriptors by number and
reports a closed one (`POLLNVAL`, or failure with `EBADF`), as on the channel. An `epoll_wait` holds its
instance instead, so closing the epoll descriptor does not end it.

A wait with a timeout is timed by the thread itself, which bounds its
`memory.atomic.wait32` by the time left (`KernelLock::sleep_on_for`); no host
timer is involved. The deadline is on the kernel's monotonic clock, read when
the call first sleeps. Once it has passed, the last look has a timeout of
zero, so a change at the last moment is still reported. A pending signal or a
cancellation ends the call with `EINTR` only if nothing is ready.

When a wait that has slept must go to the channel (its process stopped, or a
descriptor that needs the host joined the epoll set), the channel would time
it from the start again. The thread first puts the time left in the request,
in its own channel, so the call keeps its deadline.

### Parked waits

A futex wait, or a blocking lock request (`F_SETLKW`, `F_OFD_SETLKW`,
`flock` without `LOCK_NB`) that conflicts, parks in the kernel's
`wait_park`, exactly as a channel wait does, and the thread then claims the
park (`Parks::claim_direct`) and sleeps on its wake word under the park's
wait channel. Before it first sleeps it looks for a pending signal or
cancellation, as when it wakes: a signal that arrived while the program was
computing interrupts the wait. A parked lock request is re-executed by the kernel Worker's
settle whenever advisory-lock state changes, from either path. Whatever ends the park -- a
`FUTEX_WAKE` from either path, its deadline, or the kernel Worker's signal and
cancellation sweeps -- stores the result for that thread and wakes it, with no
completion queued for the kernel Worker to publish. A woken sleeper takes the
result, or withdraws the park itself on a pending signal or cancellation
(`EINTR`). A lock request releases the descriptor its park pinned
(`kernel_blocking_retry_release`) when it ends, as a completion does through
the kernel Worker. If another thread closed the descriptor meanwhile, that
release is the last close, which for a host-backed file needs the host, and for
a deleted file of the root filesystem can need a page of the image or disk. So a
lock request parks here only on another kind of descriptor whose `close` runs
here; on these, a blocking request first asks, under the same kernel lock, whether
it would wait (`advisory_lock_would_wait`, the conflict test `set_lock`
uses). If not it cannot park and runs here; if so it takes the channel,
where it would wait anyway. A park with a deadline rings the doorbell, so the kernel Worker
re-arms its park timer to cover it. When exec or exit retires the image, the
kernel drops its parks and wakes their direct sleepers. A woken sleeper finds
no result and its call no longer eligible, so it returns to the channel path,
whose retirement marker ends the thread. Without that wake it would sleep
until the host's retirement limit and then be terminated. When a signal
killed the process, the woken sleeper instead sees the pending signal, its
call reports the exit (`DIRECT_EXITED`, below), and the thread waits on its
idle channel.

A requeue runs directly as well. musl's condition variables issue one for
every waiter a broadcast wakes after the first, moving it from its
predecessor's barrier onto the mutex. A requeue only changes which word a
park answers to (`WaitQueue::retarget`), so it moves direct and channel parks
alike, and whichever path later wakes the new word ends both kinds as a wake
on the old word would. The channel's host checks a requeue's second address
before the kernel sees it, so a requeue whose second address that check would
reject stays on the channel and fails as it always has.

A `nanosleep` or `clock_nanosleep` does not park. On the channel the kernel
Worker must time a sleep, since the sleeping thread runs no kernel code. A
thread in a direct call can, so it keeps the sleep to itself
(`runtime_core::direct_sleep`): it waits on its wake word for the time left,
in intervals the heap safepoint allows, and each time it wakes it takes the
lock and decides again from the kernel's clock and its own signals. No
JavaScript timer is involved, so a sleep can end in less than the
millisecond such timers round up to, and the kernel Worker does no work for
it.

- A caught or fatal signal that targets the thread ends the sleep with
  `EINTR`, whatever `SA_RESTART` says, and stores the unslept time in `rem`
  (`EFAULT` if it cannot). An ignored signal does not end it.
- A default-action stop does not end it either. The sleeper applies the stop
  to its process, rings the doorbell so the kernel Worker tells the parent,
  and waits for the process to continue. The deadline keeps running, so a
  sleep whose deadline passed meanwhile ends when `SIGCONT` arrives.
- A shared file mapping or SysV attachment made by another thread does not
  matter to a sleep already under way, so the sleep stays where it is. Only a thread whose image was
  replaced, or that no longer exists, goes back to the channel. A sleep sent
  there for any other reason would start again at its full length.

The sleeper decides signals for its own thread only. `wait_park`'s sweep
covers every process and consumes the mark that the kernel Worker's
`rt_sigtimedwait` pass must see first.

## Exits and the doorbell

A default signal action can end the process during a direct call: `SIGPIPE`,
`SIGXFSZ`, or a default action applied when a signal is handed off. The entry
then rings the doorbell and returns `DIRECT_EXITED`. The kernel Worker learns
of the exit as of any other (`FLAG_ENDED`), and the submit module parks
the thread on its idle channel until the host changes the channel's status.
Process teardown sets every idle channel of the process to `Teardown` and
notifies it (`kernel_channel_retire`), as it
completes every pending one, so each such thread leaves Wasm with an
`unreachable` trap and its Worker publishes its quiescence fence instead of
being terminated. The Worker reports that trap as its retirement, not as a
failure (`trapProcessWorker` in `host/src/program/syscall-submit.ts`).

A thread asleep in a direct call when the host ends its process has an idle
channel too, but it would not look at the status until something woke it. So
when the host ends a process or destroys the computer, it first asks the kernel
to end each such sleep (`kernel_channel_retire`). The kernel marks the
thread and wakes it. A marked thread makes no more direct calls: it makes the
call it slept in again on its channel. There the host answers it as it answers
a thread that was blocked on the channel, and the program runs its cooperative
exit. The host leaves the status of that channel alone, because `Teardown`
would end the thread without an exit.

The doorbell is also rung when a direct call leaves something for the kernel
Worker: a call that waits in the kernel and can go on (`Parks::awaits_settle`),
or that is over (a direct `FUTEX_WAKE` ends such waits), and the Worker answers
it in its channel; a process that ended; or a notice for the host, such as a
reader opening a stream that the host must fill, or a change to a file that the
host watches (`wakeup::host_work`). A pipe transfer or a lock release that nobody
waits for rings nothing, and neither does an idle thread's futex wait. After its
own entries the kernel Worker asks the same (`kernel_direct_owes_settle`), under
the lock.

Some steps end with work for the whole computer: descriptors that were on their
way through a socket which is gone are closed, and noted display records go to
the GPU worker. That needs the host's files, the computer's storage or the GPU
worker, which only the kernel Worker reaches. So it finishes this work before
each of its entries gives the lock back (`finish_leftovers`), and no program's
Worker finds any. A direct call that leaves some itself rings the doorbell.

## Failure rules

A thread that dies inside kernel code leaves kernel state half-updated, and
the kernel cannot repair it. The rule is truthful failure, not recovery:

- Poisoning changes the lock word, for good, to a value no held word has
  (`POISONED`, the waiters bit alone), then wakes every waiter. Every
  acquisition, every waiter and every reacquisition after a sleep then traps
  instead of waiting forever, and a release never clears it (releases are
  compare-exchanges). Changing the word matters: a waiter that marked the
  word and was about to sleep on the value it saw finds a different value
  and returns, where a poison that only set a flag could slip its wake in
  before that sleep (the loom model found this in the earlier lock). The
  lock keeps naming the holder that died (`kernel_direct_lock_holder`).
- A trap in a direct call unwinds into the process Worker with the lock held.
  `kernel_direct_poison_if_held` poisons the lock if this thread holds it; an
  instance that has not attached never mistakes the kernel Worker's lock
  ownership for its own. A trap while attaching poisons too: the attaching
  instance holds the lock under its own owner id, which the boot area's word
  names while it attaches.
- `kernel_direct_poison_if_holder` poisons the lock if a given Worker holds
  it. It touches only the lock's atomics, so the host can call it without
  taking the lock after a Worker is gone. Because the word names its holder
  from the instant of acquisition, no Worker that dies holding the lock goes
  unseen.
- A Worker that ends while it has the boot area, but not the lock, poisons
  nothing: the area has only a stack and a TLS block, which the next Worker
  starts afresh, and what a Worker changes in the kernel, it changes under the
  lock. The Worker supervisor (below) gives the area back. It does so only when
  the Worker's life lock is free, or, on a host without Web Locks, at its
  `exit`. In a browser `terminate()` returns before the Worker has stopped, and
  two Workers must never stand on that stack.

The kernel's next entry then traps, and the host fails that kernel instance
with a message naming the dead holder's process (and thread).

### The engine's stack

An in-thread call runs on what its program left of the Worker's native stack.
No engine lets Wasm code catch a stack overflow, so one inside kernel code
would poison the lock and stop the computer for the mistake of one program.

The kernel therefore makes sure of its room before it takes the lock. Each call
first enters `kernel_direct_reserve_64k` (or `_32k`), a function whose frame is
as large as its name says. Engines give a function its whole frame when they
enter it and compare that with the stack's limit, although the code that needs
the frame is in a branch that never runs. With too little room the overflow
happens there: the program dies with `SIGSEGV`, as for any stack overflow, and
nothing else is affected. Attaching a kernel instance makes the same check
first (`kernel_direct_reserve_stack`), and so does a thread's first in-thread
call, because fork code may have attached the thread when more of the stack was
left. There it runs under JavaScript, which can catch the overflow: such a
thread makes its system calls through the channel. This check asks for 32 KiB
more than a call needs, because the thread's next calls can come from a little
deeper.

How much the kernel needs is the engine's, so it is measured, with 21 kinds of
system calls (2026-12-26):

| Engine | Enough | Reserved | A Worker's stack for Wasm |
|---|--:|--:|--:|
| V8 (Node 24, Chromium 160) | 64 KiB, 32 KiB is not | 64 KiB | about 4 MiB, 0.5 MiB |
| Firefox 162 | 16 KiB | 64 KiB | about 1 MiB |
| WebKit 27.2 | 16 KiB | 32 KiB | about 0.2 MiB |

V8's need is not the kernel's own code: 4 KiB were enough for that, also with
only its baseline compiler. V8 compiles a JavaScript function on its first call, throws a
stack overflow if less than 40 KiB are left for that, and may drop the compiled
code later. The host's clock is such a function. An import that a direct call
reaches must therefore stay small, and new kernel code that recurses or needs
large frames must be tried with
`host/test/fixtures/stack-exhaustion-in-syscall.c`.

## First use

Engines compile a Wasm function, or start interpreting it, when it is first
called, so the first in-thread call of a kind costs more than later ones.
Every process Worker runs the module the kernel Worker compiled, and engines
share its code within one host process or page, so most of the cost falls
once, on the first program of a computer to make that kind of call.
A process's first write lock, conflict query, replacement and unlock on a
tmpfs file together took (medians, 2026-12-22, Apple silicon):

| | First program of the computer | Later programs |
|---|---|---|
| Node 24 | 0.34 ms | 0.01 ms |
| Chromium 160 | 0.28 ms | 0.01 ms |
| WebKit 27.2 | 0.14 ms | 0.02 ms |
| Firefox 162 | 0.02 ms or less (one clock tick) | the same |

The same four calls take about 2 µs once warm.
`lock_first_use_us` in the `syscall-io` benchmark
([profiling](profiling.md#syscall-io)) measures it.

Nothing compiles the path ahead of time. No engine ships a standard way to
ask for it: the WebAssembly compilation-hints proposal is off by default in
Node 24's V8, and no browser is known to ship it. The other way is to make
the calls early, which spends the same time at computer start, for every
computer, whether or not a program ever locks a file.

## Memory cost

Every instance shares the kernel's compiled code and its one memory. What a
process Worker adds is the instance itself: on Node, 0.3–0.7 MiB with nothing
running, plus the per-thread state above. With 100 processes the kernel's
memory grew from 10.1 to 12.3 MiB.

## Host side

The host uses the direct path when the kernel has the `direct-entry` exports
and the program imports `kandelo.syscall-submit.v2`, as every program linked
with the SDK does. `directSyscalls: false` on
`NodeComputerInternals` or `BrowserComputerInternals` (`KernelConfig.directSyscalls`) turns it
off, and so does `KANDELO_DIRECT_SYSCALLS=0` on Node: each Worker then links the
submit module's channel export (`DirectKernelAttachment.syscalls` is false).

A Worker attaches its kernel instance on its first eligible syscall
(`KANDELO_DIRECT_ATTACH_AFTER` on Node names a later one; the calls before it
use the channel), or when its side of `fork` first needs it. Attaching binds a kernel instance to the process and
creates the thread's descriptor (below); each direct call then saves about
33 µs over the channel.

While the kernel Worker's syscall log (`enableSyscallLog`,
`KERNEL_SYSCALL_LOG` on Node, or `syscallLogPtrWidth: 4`) covers wasm32
processes, no Worker runs a call itself, so the log shows every call.
`getDirectSyscallCounts()` on
`NodeComputerInternals` and `BrowserComputerInternals` reports, per syscall, how many calls ran
directly and how many fell back.

### Attaching a Worker

The kernel Worker hands each process Worker and each pthread Worker a
`DirectKernelAttachment`: the kernel module, the kernel memory, the pid and
tid, and an owner id of that Worker's own within its process generation (a
pid and its process memory). The submit module's `direct` import is a
one-slot trampoline (`host/src/direct/trampoline.wat`). Its first call
attaches:

1. Take the kernel instance the Worker prepared, or instantiate the kernel
   module on the shared kernel memory now. The instance reaches process
   memory through `host/src/direct/procslots.wat`, three forwarding exports
   whose table is still empty.
2. Instantiate the bridge module (`host/src/direct/bridge32.wat`), which
   copies between kernel memory and this process's memory only,
   bounds-checked in Wasm, and put its exports in that table. For a wasm64
   process it is `host/src/direct/bridge64.wat`. For a grouped
   process the bridge is `host/src/direct/groupbridge32.wat`, which copies
   between kernel memory and the group's memory. It checks and translates
   every guest range with the SDK access module (`group_access.rs` compiled
   to Wasm), and refuses once the kernel has stopped the replica.
   These modules import two memories, which Safari can run since 27.3. In an
   engine that refuses them, `host/src/direct/script-bridge.ts` makes the same
   copies in JavaScript for fork and the loader, whose state is in the
   kernel's memory, and the process sends its system calls to the kernel
   Worker.
3. Take the kernel's boot area, run `kernel_direct_self_attach` on the boot
   stack, then move the instance to the new descriptor's stack and TLS.
4. Store the kernel's `kernel_direct_syscall` export in the trampoline's slot.

A spare Worker (`SpareWorkerPool`, [architecture](architecture.md)) prepares
its instance before a launch takes it: the Worker supervisor's adapter sends
it the kernel module, memory and import list (`DirectKernelPreparation`,
which the kernel Worker gives the supervisor before its first launch) as
soon as it starts, and it instantiates while it waits. An instance prepared on another
kernel memory is never used: each kernel memory has its own `kernelId`.
Attaching from a prepared instance takes about 0.01 ms on Node, against
0.4-0.6 ms to instantiate.

A Worker asks for the size of the kernel memory when it receives it
(`synchronizeReceivedKernelMemory`). Node's V8 can miss that another Worker is
growing the memory at that moment, and the allocations of an attach, made with
the kernel lock held, would then trap
([`V8-SHARED-MEMORY-GROW-MISSED-ON-RECEIPT`](../tests/runtime-workarounds/V8-SHARED-MEMORY-GROW-MISSED-ON-RECEIPT/entry.md)).

Every later call goes from the program through the submit module straight
into the kernel instance with no JavaScript. The few host imports a direct entry can reach (the clock and
random bytes) check their kernel destinations and answer `EFAULT` instead of
throwing while the kernel lock is held. Every other host import belongs to the
kernel Worker; the eligibility rules above keep direct calls away from them.
Should one be reached anyway, the instance answers `ENOSYS` and logs a console
error naming the import, so the gap is visible rather than a silent failure.
Process and pthread Workers attach, grouped ones included; each thread has its
own kernel instance, stack and descriptor. Those of wasm64 processes run no
system calls there, only their side of `fork`.

### The program's side of fork

What a forking thread keeps about its forks, and the order of the steps, is
Rust: `crates/process-runtime`, which the Wasmtime host links directly. In a
JavaScript host it is part of the kernel module and runs in the thread's own
instance. `crates/kernel/src/wasm_api/fork_core.rs` exports it
(`kernel_fork_core_*`) and `host/src/program/fork-core.ts` calls it. It keeps the saved
frames and their order, the records of each module's globals and tables, the
list of changed table pages, how each saved reference is made again, and the
sequence of steps. JavaScript still does what needs the engine: it tells
whether two references are the same, calls the module that makes one
(`host/src/program/fork-references.ts`), and resumes the stack.

- A step that only the engine can do, such as calling an export of the program,
  is returned to JavaScript, which does it and asks for the next one.
- The state is one block of 32 KiB for each thread that needs it, its own stack
  included. Whatever grows with the program is in the program's memory, because
  kernel memory never shrinks.
- The calls hold the kernel lock only while they make that block. They map
  memory in the program by a system call on the thread's channel
  (`host_proc_map`, `host_proc_unmap`), and the kernel Worker that serves it may
  need the lock.

### The kernel Worker

Every kernel entry from the kernel Worker takes the kernel lock too, and
waits for it like any other holder. A process Worker holds the lock only
while its instance runs one syscall's kernel code, which never waits on the
kernel Worker (a direct sleep releases the lock first), so the release always
comes. A holder that fails inside kernel code poisons the lock: a process
Worker whose direct syscall traps does so itself (`poisonIfHeld` in
`host/src/program/main.ts`), and the Worker supervisor does it for a Worker
that went away holding the lock (below). The kernel Worker's wait then
traps, and the entry gate (`host/src/kernel/entry-gate.ts`) fails the kernel
instance with a message naming the dead holder's process, read from the
poisoned lock word, instead of hanging. The gate therefore never defers or
refuses an entry because a process Worker is in the kernel; it still queues
or refuses one while the kernel Worker itself is inside another entry, as
without the in-thread kernel.

The kernel Worker also checks a Worker that went away with
`kernel_direct_poison_if_holder` before making any kernel entry for it
(`DirectWorkers.failIfHeldLock`), which names the process when the kernel
Worker was not already waiting for the lock. It asks only about the Worker
that went away: the process's other Workers may still run, and one of them
may hold the lock for a syscall of its own.

### The Worker supervisor

A Worker's `error` and `exit` events are delivered on its parent's event
loop. Were the kernel Worker the parent of the process and pthread Workers,
a holder that died while the kernel Worker slept waiting for the lock could
never be seen: the one event loop that would see it is the one blocked. So
the host starts a second Worker beside the kernel Worker, the Worker
supervisor (`host/src/supervisor/supervisor.ts`), and joins the two with a
MessageChannel. The browser host starts it from the process Worker entry
(`program/browser/program-worker.ts`), so it needs no bundle of its own, and the Node
host from `supervisor/node/supervisor-worker.ts`. Process Workers stay at nesting
depth 2 (page or host, supervisor, process Worker). If either Worker fails,
the host fails the computer and ends both; ending the supervisor ends every
Worker it owns.

- The supervisor owns every process and pthread Worker and the spare pool
  (`SpareWorkerPool`), through the hosts' ordinary `WorkerAdapter`. Other
  Worker kinds (the GPU worker, the browser's process-memory
  factory) stay with the kernel Worker; none of them imports
  the kernel memory.
- The kernel Worker's adapter (`host/src/kernel/supervised-worker-adapter.ts`)
  stays synchronous: `createWorker` makes a `MessageChannel` for the
  Worker, posts the init on its own end (structured clone, and any clone
  failure, happen there and then), sends the other end to the supervisor
  and returns a handle. The supervisor gives that end to the Worker as its
  first message (`KernelPortMessage`), and the Worker reads its init, and
  the rest of a grouped launch, from it, then closes it. Everything the
  kernel posts to the Worker takes that channel, so the supervisor never
  receives a process memory: on JavaScriptCore every object of a shared
  memory keeps the memory's whole maximum (1 GiB for a process memory)
  reserved until it is collected, and the supervisor allocates so little
  that it rarely collects. When it relayed the inits, the memories of ended
  processes stayed reserved there until a WordPress computer could not
  construct another process memory while starting. The Worker's own
  messages, and its `error` and `exit`, travel over the one channel to the
  supervisor in the order the supervisor saw them, so a Worker's last
  messages always arrive before its exit, as with a Worker of its own; they
  carry no memory and no transfer list.
- `createWorker` has returned when the engine refuses a Worker. The supervisor
  then answers `refused`, not `error`: nothing ran, so `fork` and `vfork` can
  still fail with `EAGAIN`, and the memory can be used again at once.
  Some refusals come later, as an `error` event: Node has no file descriptor
  left (`ERR_WORKER_INIT_FAILED`), or a browser could not load the script. So
  the supervisor has to know whether a Worker ran anything. Its messages cannot
  say it, since an engine may deliver an `error` before a message that the
  Worker sent earlier. Each launch has one shared word instead
  (`createWorkerBeginning`): the Worker marks it with its life lock held and
  before it runs anything, and the supervisor marks it when the Worker fails or
  ends. Whoever is first decides. A Worker that the supervisor gave up never
  begins, and its launch is answered `refused`.
- The kernel waits for a host's word about every Worker without a time limit,
  so the host must notice each end, also one without a word.
  `host/test/ends-at-each-step.test.ts` takes Workers away at each step of
  their start and at their last message.
- A launch therefore takes the supervisor and the spare Worker several
  messages, after both may have been idle for long. On WebKit an idle worker
  can ignore its messages for a second after the first
  ([`WEBKIT-WORKER-OVERDUE-TIMER-STALL`](../tests/runtime-workarounds/WEBKIT-WORKER-OVERDUE-TIMER-STALL/entry.md)),
  so there every Worker takes a few extra turns of its event loop after each
  activity, then goes quiet (`host/src/program/worker-event-loop-turns.ts`).
- `create` carries the Worker's owner id and life lock, which the lock checks
  below need.
- The supervisor never takes the kernel lock. It holds a kernel instance
  that never attaches (`host/src/direct/direct-lock-observer.ts`), running on
  a stack of its own (`KANDELO_DIRECT_OBSERVER_STACK`), to call
  `kernel_direct_lock_holder`, `kernel_direct_poison_if_holder` and
  `kernel_direct_bkl_prepare_wait`.
- When a Worker it owns fires `error` or `exit`, and after it terminates
  one, it runs `kernel_direct_poison_if_holder` for that Worker's owner id
  first and forwards the event after. The poison ends the kernel Worker's
  wait, as above.
- Life locks cover a Worker that ends with no event at all. Before a process
  or pthread Worker runs its program it takes the Web Lock
  `kandelo-worker-life:<kernel>:<owner>` (`host/src/supervisor/life-lock.ts`)
  and holds it until its activation returns; it then tells the supervisor,
  which queues a request for the same lock. The grant means the Worker can
  no longer hold the kernel lock, and the supervisor runs the same poison
  check. It is not proof that the Worker has ended: after its activation
  returns the Worker still posts its terminal fence (and, on
  JavaScriptCore, drains), so termination still waits for those or an
  event. `<kernel>` is a random id per kernel: Web Locks are shared by every
  kernel of an origin, or of a Node process. Node shares Web Locks across
  worker_threads; a host without Web Locks (Bun) relies on the events alone.

When a direct call ends its process or leaves work for parked channel
requests, it rings the doorbell, a word the kernel Worker waits on. The
kernel Worker then runs the same termination and wakeup processing it runs
after a channel call.

The kernel Worker frees a generation's descriptors (every owner of it) when
that generation is retired, including an exec's superseded image, and a
pthread's when its Worker is reclaimed after the thread exits. If the
retired Worker still holds the lock (`kernel_direct_poison_if_holder`), it
died inside kernel code: the kernel Worker poisons the lock and fails the
kernel instance with a message naming the process (and thread).

A pthread cancelled by another thread may be asleep in a direct syscall,
with no channel request to answer. The kernel marks the thread's descriptor
and wakes it; a sleeping cancellation point returns `EINTR` and libc acts on
the cancel.

### Stopping a Worker

A Worker is not terminated while it holds the kernel lock, or while it
attaches. An attaching Worker has the boot area, and may be waiting for the
kernel lock with it, so the lock word alone would not name it. Ended there, it
would leave the area taken, and no later program could attach. The kernel
Worker's `ProgramRuntime` (`host/src/kernel/program-runtime.ts`, both hosts) asks the supervisor, which
waits, with no time limit, until the boot area's word does not name that Worker
(`Atomics.waitAsync`), and then until the lock word does not
(`kernel_direct_bkl_prepare_wait`, then `Atomics.waitAsync` on the value it
returned). Then it calls `terminate()` and runs the poison check. A Worker
holds the lock only for one syscall's kernel code, so the wait ends; one
that dies instead is poisoned by the death handling above, which ends the
wait too. On WebKit the wait keeps the delivery timer of
`WEBKIT-WORKER-WAITASYNC-LOST-WAKE` running.

#### Ending Workers on JavaScriptCore

On JavaScriptCore a Worker must not end while one of its instances is still
registered on a shared memory another Worker grows
(`JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN`). The Worker retains every such
instance until its activation returns. It then posts its terminal fence
(`memory_quiescent`), so the kernel reaps the process at once, and drains:
it drops the instances and waits, keeping their memories alive, until a
`FinalizationRegistry` reports each one collected
(`host/src/program/wasm-instance-retention.ts`). Each kernel instance is recorded
with the exact `WebAssembly.Memory` object it imports, because a Worker that
prepared as a spare received the kernel memory more than once, as separate
objects. The registry itself stays reachable through `keepReachable`
(`host/src/program/keep-reachable.ts`): a registry that is collected reports
nothing, so the Worker would never end and would keep its process's memory
reserved. It then posts
`kandelo_instances_drained` to the supervisor and closes. The supervisor
calls `terminate()` only after that message, or once the Worker is gone
(`WorkerSupervisorOptions.terminateAfterFence`). Every instance a process or
pthread Worker creates on a shared memory is retained this way, helpers and
cached ones included, so an exited pthread's Worker ends within
milliseconds while its process runs on.

Old instances die only in a full collection. To get one promptly without
allocating, each turn of the drain clones the buffer of every memory it
keeps alive and drops the clone: JavaScriptCore charges each new wrapper of
a shared buffer with the buffer's whole length, so a few clones take the
Worker past its collection budget, and the collection that follows is a
full one. A drain takes 1-5 turns, typically 2 to 4 ms. It starts by emptying the
table through which the kernel instance calls this process's bridge
(`releaseDirectKernel`): a table made when the spare prepared is old by then, and
kept the bridge alive for about 100 turns, half a second of collections for each
ended program. Allocating real
garbage instead costs in proportion to the Worker's memory, process memory
included: up to 3 GiB per thread of MariaDB, and its threads ending
together took the page past WebKit's memory limit. Waiting for the
collector's own timers took up to 46 s. Should the engine's accounting
change, the drain gets slower, not unsafe. The wait has no time limit; an
instance that stays reachable is a leak, which the Worker reports every
30 s, and the drain slows to one turn a second after 1,024 turns without
progress.

Such a leak shows in no program, only in memory. For tests, each Worker also
shares the Web Lock `kandelo-worker-exists` for as long as it exists
(`holdWorkerExistsLock`), and the engine grants that lock to one alone once
the last Worker is gone. `ended-workers.spec.ts` waits for that after one
program of each kind that keeps instances in its own way.

If the Worker's activation has returned (its life lock was released), its
fence follows at once and the supervisor answers the kernel after it, so
the kernel sees an exact retirement. Otherwise the Worker is still running
guest code: the supervisor answers at once, the kernel retires the process
as forced, and the Worker fences and drains when its thread leaves Wasm.

A thread leaves Wasm at its next system call, which finds its channel
retired. One that computes, or sleeps in its own `memory.atomic.wait`, may
make none. `terminate()` may not be called before the drain, and WebKit's does
not stop a Wasm loop
([`JSC-TERMINATE-WASM-LOOP`](../tests/runtime-workarounds/JSC-TERMINATE-WASM-LOOP/entry.md)).
So the kernel worker also clears the thread's **retirement word**, which
follows its channel (`kandelo_shared::retirement`), after storing beside it
whether the process ended or exec replaced the image. On JavaScriptCore the
host adds **retirement checks** to the programs it loads
(`crates/retirement-checks`). They read the word at every loop header, before
calls outside loops that branching recursion or tail calls could repeat, and
before each 100 ms slice of a program's own atomic wait, and trap when it is
clear. The Worker then fences and drains as above.

- Every new channel's word holds the channel's own address (`prepareChannel`,
  `host/src/program/process-memory-views.ts`), and each check in a loop loads from the
  address the one before it loaded. JavaScriptCore then cannot move the
  load out of the loop, and no costlier atomic load is needed. A program whose
  channel was not prepared traps at its first check.
- The kernel worker clears the word only for a thread that is not waiting for
  a system call. One that is waiting is answered, as before.
- Main programs are rewritten once per compilation, in a Worker of the kernel
  (`host/src/kernel/retirement-checks-service.ts`), so other processes' system calls
  do not wait. Libraries that programs are linked against are rewritten
  there too. The process Worker rewrites its side modules, and the fork
  resume generator's Worker rewrites the code it generates. The checks of a
  library that other programs share import the channel's address, so one
  compiled module serves them all.
- Everything else that uses a program's bytes, fork resume included, keeps
  the original. Function indices do not change.
- Programs in memory groups have safe points of their own and get no checks,
  only the waits described next.
- Other engines run programs as built. They stop a terminated Worker's loop.

Clearing the word needs a kernel. When a page is reloaded, or left for another
page of its site, the browser ends the kernel's Worker and the supervisor too,
and WebKit leaves a computing program running. So every 65,536 checks
(`CHECKS_PER_WAIT`), counted in a global that the rewriter adds, a thread waits
in `memory.atomic.wait32` for no time at all. There WebKit ends a Worker that
was told to end. The same happens when the kernel's Worker fails and the host
ends the computer by force.

Computer destroy asks the supervisor to end its spares (`dispose`) and waits
for its `disposed` answer, so no spare outlives the computer. On
JavaScriptCore a retiring spare first drains its prepared kernel instance
the same way, then answers `spare_retired`.

Not closed by the wait alone: a Worker that keeps running (a thread woken
from a direct sleep, a process whose other threads still make syscalls) can
take the lock again between the supervisor's check and the engine stopping
it. It is then stopped inside kernel code, the poison check after
`terminate()` poisons the lock, and the computer fails naming it; it never
deadlocks. A thread that traps inside kernel code poisons the lock first
(`kernel_direct_poison_if_held`), then reports a kernel fault.

`directSyscallCounts()` reports, per syscall, calls served directly and calls
sent back to the channel; the Node kernel Worker prints them at shutdown with
`KANDELO_MEMORY_REPORT=1`.

## CPU time

The kernel estimates a thread's CPU time (`runtime_core::cpu_time`). A thread is
in its program, which is user time; in a call that the kernel Worker serves,
which is system time; or waiting, which is neither. Reading the clock for each
direct call would cost more than many of them do, so a direct call counts as
user time unless it sleeps.

## Syscall trace

The kernel records the syscall trace and each process's recent-syscall
history itself (`crates/runtime-core/src/syscall_trace.rs`), so direct calls
appear beside channel calls. Without a trace subscription, noting a call only
stores its raw number and arguments in the process's history (see
[profiling](profiling.md)). A call is noted by the path that runs it: a
direct call once it cannot fall back any more, and one that falls back when
the channel runs it.
A call that sleeps in the process Worker and is then taken over by the channel
(the process stopped, or gained a shared file mapping, while it slept) is noted
twice. That cannot happen to `nanosleep`, which stays in the process Worker.

## Tests

- `crates/runtime-core` unit tests with `--features direct-entry,lock-order`:
  the lock, the lock-order checker, the sleep queue and what ends a direct
  sleep.
- `tests/kernel-sync`: the same lock module compiled standalone, with loom
  models of mutual exclusion, contended wakeups, the sleep handoff, a sleep
  whose timeout runs out as a wake arrives, a passive
  observer on the lock word, an observer that marks the lock before it waits
  and must be woken by the release, a holder that dies at any point after
  taking the lock (the word names it, and poison ends a contender's wait),
  and the supervisor's wait for one holder, ended by its release or by
  poison. Its model futex wakes exactly as many waiters as asked, so a lost
  single wake is visible to it.
- `tests/kernel-sync/direct-kernel-check.mjs`: several instances of a built
  `direct-entry` kernel on one memory in Node, checking the failure rules,
  that the lock word names its holder from the acquisition, the observer
  case on the real lock, and a holder Worker killed while another thread
  sleeps waiting for the lock: an observer instance poisons the lock and
  the sleeper traps.
- `host/test/worker-supervisor-dead-holder.test.ts`: a process Worker ends
  outright inside a direct syscall, holding the lock, while the kernel
  Worker sleeps waiting for it; the computer fails naming the process
  instead of hanging.

- `host/test/stack-exhaustion-in-syscall.test.ts` and the browser spec of the
  same name: programs and threads that run out of stack while they make system
  calls, each of which must die alone, and forks from the deepest stack that has
  room, whose children must be able to go on.
- `host/test/fork-without-multi-memory.test.ts`: forks with the JavaScript
  bridge, and a check that no other module needs two memories.
- `host/test/grouped-direct-bridge.test.ts`: the grouped bridge against
  `GroupProcessAddressSpace`, which must allow and refuse the same accesses,
  and the grouped submit module's order of checkpoints, in-thread call and
  channel.
- `host/test/grouped-in-thread-host.test.ts`: a grouped program run through
  `NodeComputer`, whose Worker supervisor owns its Workers, with direct
  syscalls on and off. The browser spec below does the same through
  `BrowserComputer`.
- `host/test/direct-syscall-glue.test.ts`: an SDK program run through the
  Node host with direct syscalls on and off. It
  checks that the program imports the submit extension and not the kernel
  entry, the program's results and the kernel's per-syscall counters. A threaded probe checks
  pthread Workers: four threads' `getpid` calls, pipe ping-pong between
  threads that sleep and wake in direct reads, and cancelling a thread asleep
  in a direct read. Other cases check that direct calls reach the syscall
  trace with decoded arguments, that a thread asleep in a direct read uses no
  CPU time (`direct-syscall-cputime.c`), that `nanosleep` ends as it does on
  the channel through signals, stops, shared mappings, exit and exec
  (`direct-syscall-sleep.c`), and that the syscall log keeps every
  call on the channel. `direct-syscall-stream.c` exchanges messages in
  lockstep over Unix stream sockets, and over TCP within the computer, once
  with both processes in their Workers and once with one of them on the
  channel, so a wakeup lost in either direction hangs it; it also covers
  signals, `SO_RCVTIMEO`, cancellation, another thread closing the socket,
  passed descriptors and a TCP reset.
  `direct-syscall-eventfd.c` does the same for eventfd, with a writer waiting
  on a full counter and several threads on one semaphore, and
  `direct-syscall-poll.c` for `poll`, `ppoll`, `epoll_wait` and `select`, with
  timeouts, a process stopped in a timed wait, one-shot and edge-triggered
  registrations, and sets that need the host.
  `direct-syscall-accept.c` accepts connections in lockstep with another
  process and among threads, and covers what ends a waiting `accept`, socket
  options, names, `shutdown` and changes to epoll sets.
  `direct-syscall-outside.c` is a server whose peer is outside the computer:
  it waits in-thread for connections, bytes and room that the host provides.
  `tcp-peer-closed.c`, which `host/test/tcp-peer-closed.test.ts` runs on Node,
  covers what sending to a closed TCP peer reports and which waits it ends.
  `apps/browser-demos/test/direct-syscall-glue.spec.ts` runs these probes in
  Chromium, Firefox and WebKit.
- `crates/runtime-core` tests
  `every_unix_stream_change_wakes_its_in_thread_sleepers`,
  `every_local_tcp_change_wakes_its_in_thread_sleepers`,
  `eventfd_changes_wake_their_in_thread_sleepers`,
  `a_syncobj_signal_wakes_an_eventfd_reader_asleep_in_thread`,
  `accepts_urgent_data_and_closes_wake_an_in_thread_poll` and
  `every_registered_change_wakes_an_in_thread_epoll_wait`: each change that
  can end a wait wakes a sleeper registered for it.
- `apps/browser-demos/test/launch-after-idle.spec.ts`: `fork`, `exec`,
  `posix_spawn` and `pthread_create` on a computer that has been idle, with
  the in-thread kernel on and off, in the three browsers. It fails if two of
  three launches meet WebKit's one-second stall, or any of three forks from
  places that the host has no code for yet.
- `apps/browser-demos/test/bundled-process-churn.spec.ts`: a page built for
  production starts at least 100 programs one after another, with the
  in-thread kernel on and off, in the three browsers. On WebKit it fails with
  `ENOMEM` if the Workers of ended processes do not end.

- `host/test/direct-shared-memory.test.ts` and
  `apps/browser-demos/test/direct-shared-memory.spec.ts`: two processes learn
  of each other's stores to anonymous shared memory only through in-thread
  calls: pipe bytes, `flock` and record locks. One also stores and then
  blocks in `nanosleep`, `poll`, `epoll_wait` or a read of a socket, an
  eventfd or a pipe, while the other watches for the store.
- `host/test/direct-file-reads.test.ts` and
  `apps/browser-demos/test/direct-file-reads.spec.ts`: a program checks every
  byte it reads from an image, an image file and a journaled saved computer,
  with direct syscalls on and off, and the counters show which path ran. On
  Node also an unrelated host mount and a file still to be downloaded. The unit test
  `a_refused_kifs_read_leaves_nothing_behind` refuses each storage access of
  every such call in turn.
- `host/test/direct-host-lookups.test.ts`: a program prints what every lookup
  in a host directory says, through symlinks in and out of the mount, with
  direct syscalls on and off, and the counters show which path ran.
- `host/test/direct-host-files.test.ts`: the same for a program that opens,
  reads, writes, maps and closes files in a host directory, alone, with a
  child and with a thread; and no descriptor outlives the computer.
- `host/test/direct-host-changes.test.ts`: the same for one that creates,
  renames, links and removes entries and changes their modes, owners and
  times, also named pipes, sockets and what it may not change; and the native
  directory ends up the same.

The `cargo-workspace` CI suite runs the first three and builds both
`direct-entry` kernel variants; the PR check type-checks `runtime-core` with
the features. The `vitest` suite runs the glue test on the shipped kernel.

## Limits

- System calls of wasm64 processes always use the channel.
- Waits with a signal mask (`ppoll`, `pselect`, `epoll_pwait`) use the
  channel.
- A grouped process's calls that would sleep take the channel (above).
- While any process has a shared mapping of a file, every process's calls take
  the channel. If only files in host directories are mapped, just the calls
  that read, write or truncate a file do.
- Group storage (`host_group_memory_*`) is reachable only from the kernel
  Worker. An in-thread `open` that needs it, such as procfs generating a
  grouped process's `status`, fails with nothing left behind and is run
  again on the channel. Any other in-thread call that reached it would fail
  with `ENOSYS`; the eligibility rules keep such calls away from it.
- A program the host launched from bytes, not from a path, is a file the host
  holds. An in-thread `open` or `stat` of its `/proc/self/exe` finds that out
  only after it resolves the path. It changes nothing and is run again on the
  channel.
- Writes to rootfs files, `readv` of one, and the first read of each page use
  the channel. So do devices, listing a host directory, opening a file there
  other than to read it, appending to one, and Unix datagram sockets, `socket`,
  `socketpair`, `bind`, `listen` and `connect`.
- Bun has the JavaScriptCore defect of
  [`JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN`](../tests/runtime-workarounds/JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN/entry.md),
  and the Node host has no drain, so Bun itself can crash when a thread ends
  while memory grows; see the entry's "Known gaps that remain" section.
- On JavaScriptCore, retirement checks slow programs down for as long as they
  compute: by 2 to 3% on average over eight programs, up to 10% for perl, and
  28% for a tiny recursive function. They also add up to about
  0.2 seconds, by the program's size, to each launch that compiles it
  ([measurements](../tests/runtime-workarounds/JSC-TERMINATE-WASM-LOOP/entry.md#workaround-and-its-cost)).
  A program the host cannot add them to
  still runs, with a console warning; if it is killed while it computes, its
  Worker runs until the computer is destroyed.
