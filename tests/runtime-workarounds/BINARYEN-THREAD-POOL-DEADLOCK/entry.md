# BINARYEN-THREAD-POOL-DEADLOCK

Status: confirmed. Seen in Binaryen 134 (`version_134.a`). Not filed: the
maintainer files it.

## Defect

At its start `wasm-opt` makes one thread for each processor. When the system
refuses it one, `ThreadPool::initialize` (`src/support/threads.cpp`) catches the
`std::system_error`, ends the threads made so far, and means to go on without
any ("failed to create a thread - don't use multithreading, as if num cores ==
1").

It never gets there if at least one thread was made before. `initialize` holds
`threadMutex` while `threads.clear()` joins each of them. Such a thread is on its
way to `notifyThreadIsReady()`, which takes the same `threadMutex`. The thread
waits for the lock, the owner of the lock waits for the thread, and the process
hangs. If the first thread is refused, there is nothing to join, and `wasm-opt`
goes on as meant.

On macOS the released `wasm-opt` does not get as far as this. It aborts with an
uncaught `std::system_error` whichever thread is refused, so the `catch` above
never runs. The dev shell's build has a private copy of the exception's type
information (`__ZTINSt3__112system_errorE`), where libc++ throws its own; that is
probably why it does not match. The same file built without that copy catches the
exception, and hangs.

## Why Kandelo is affected

`cc` in the guest runs `wasm-opt` after linking. Kandelo refuses a thread with
`EAGAIN`, as POSIX has it, when the program has no room for its 8 MiB stack or
the host makes no more Workers. A compile then hung for ever instead of going on.
With 8 threads it hung at every limit tried from 25 to 75 MB of memory for each
program, and worked at 19 MB (the first thread is refused) and from 87 MB up (none
is).

## Workaround and its cost

`packages/registry/binaryen/patches/0001-end-threads-without-the-pool-lock.patch`
gives up the lock before it ends the threads: one line. It costs nothing where no
thread is refused, and what `wasm-opt` writes does not change. Tagged sites: the
patch, `build-binaryen.sh`, which applies it, and `test/refused-thread.test.ts`.

The `wasm-opt` of the build machine (`kandeloBinaryen` in `flake.nix`) is the same
release and is not patched: there a thread is hardly ever refused. On macOS it
would abort then, which a build reports. On Linux, by reading, it can hang; nobody
has tried it.

## Evidence

- `repro/run.sh` through the driver, macOS on Apple silicon, 2026-12-30:
  `reproduced`, and three times more by hand. It judges the unchanged `threads.cpp`
  of `version_134.a`, built there, because the `wasm-opt` aborts: the dev shell's,
  and also the one of Binaryen's own release for macOS. With `lock.unlock()` before
  `threads.clear()` in that file it reports `not-reproduced`.
- Not run on Linux. There it judges the `wasm-opt` itself if that catches the
  exception.
- In Kandelo (2026-12-30, ABI 56): `cc` hangs when the third or the fifth thread is
  refused, and the process list shows `wasm-opt`.
  `packages/registry/binaryen/test/refused-thread.test.ts` hangs in all three cases
  with the release and passes with the patch.
- Binaryen's `main` branch on 2026-12-30 (`289cd3333a`) still has it, by reading:
  `initialize` is unchanged. The only later change to the file, #9554 (2026-12-21),
  is about spurious wakeups in `Thread::mainLoop`.
- A search of Binaryen's issues and pull requests on that day found no report.

The hang depends on time: a thread that is told to end before it first looks for
work leaves without the lock. The reproduction gives the first threads 0.3 seconds
before it refuses the next.

## Why this is not a Kandelo defect

The reproduction runs an unchanged `wasm-opt`, or an unchanged file of Binaryen built
for the same machine, and contains no Kandelo code. In Kandelo, small C and C++ programs whose thread is refused get
`EAGAIN` (`std::errc::resource_unavailable_try_again`), go on and join their other
threads.

## Draft upstream report

Not filed. Project: https://github.com/WebAssembly/binaryen/issues. The attachment
is `repro/`.

> **Title:** Deadlock at startup when a pool thread cannot be created
>
> `ThreadPool::initialize` handles a failure to create a thread by dropping the
> threads it has made and going on without threads. If at least one thread was
> made before the failure, it deadlocks instead:
>
> - `initialize` holds `threadMutex` (`std::unique_lock<std::mutex>
>   lock(threadMutex)`) for its whole body.
> - In the `catch`, `threads.clear()` runs `Thread::~Thread`, which joins the
>   thread.
> - That thread is in `Thread::mainLoop`, on its way to
>   `parent->notifyThreadIsReady()`, which locks `threadMutex`.
>
> We met it where a program may use little memory: the stack of a later pool
> thread did not fit, `pthread_create` returned `EAGAIN`, and `wasm-opt` hung.
>
> **Steps:** `bash run.sh` in the attached directory (written for macOS and Linux,
> run on macOS; needs a C and a C++ compiler). It loads a small library into an
> unchanged `wasm-opt` that makes the second `pthread_create` return `EAGAIN`, with
> `BINARYEN_CORES=4`. If that `wasm-opt` aborts instead (see below), it does the
> same with a small program built from your unchanged `threads.cpp`.
>
> **Expected:** `wasm-opt` goes on without threads, as it does when the first
> thread is refused.
>
> **Actual:** it hangs. The script ends it after 5 seconds.
>
> **Versions:** 134 (`version_134.a`). `main` at 289cd3333a has the same code.
>
> **Possible fix:** release the lock before dropping the threads:
>
> ```diff
>        DEBUG_POOL("could not create thread\n");
> +      lock.unlock();
>        threads.clear();
>        return;
> ```
>
> With this change, `threads.cpp` goes on in the same test.
>
> **Also on macOS:** the `wasm-opt` of your arm64 release `version_134.a` aborts
> with "terminating due to uncaught exception of type std::__1::system_error" when
> any thread of the pool is refused, also the first, so `catch
> (std::system_error&)` does not match there. In another build of 134 that does the
> same, `libbinaryen.dylib` has its own private copy of
> `typeinfo for std::__1::system_error`, which may be why. `threads.cpp` built with
> plain `c++ -std=c++20 -O2` catches it.

## Removal criteria

A **released** Binaryen, pinned in `packages/registry/binaryen` and in `flake.nix`,
on which `repro/run.sh` reports `not-reproduced`. Where its `wasm-opt` still aborts,
the script answers `inconclusive` until `repro/binaryen-134` and the version in
`run.sh` are those of that release. Then record that observation,
delete the patch, its line in `build-binaryen.sh` and in `build.toml`, keep
`test/refused-thread.test.ts` without the tag, and retire this entry.
