/*
 * What _Fork() and clone() do in both processes after they made a new one.
 *
 * musl has this in one object with _Fork(), which Kandelo's glue
 * (libc/glue/channel_syscall.c) defines, so a program that called clone() and
 * fork() had two of them and could not be linked.
 */
#include "pthread_impl.h"
#include "lock.h"
#include "fork_impl.h"

hidden void __wasm_posix_after_fork_child(void);

static void dummy(int x) { }
weak_alias(dummy, __aio_atfork);

void __post_Fork(int ret)
{
	if (!ret) __wasm_posix_after_fork_child();
	UNLOCK(__abort_lock);
	if (!ret) __aio_atfork(1);
}
