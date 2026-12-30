/*
 * Linked only when an executable's link requested its stack size: the SDK
 * passes `-u __kandelo_stack_size_requested` (kandelo-cc's
 * STACK_SIZE_REQUESTED_SYMBOL). __init_libc then makes that size the default
 * for new threads, as musl does with the PT_GNU_STACK size on Linux.
 *
 * WHY C: it is a member of musl's libc archive, beside the startup code that
 * reads it.
 */
const char __kandelo_stack_size_requested = 1;
