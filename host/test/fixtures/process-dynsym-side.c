#include "abi_constants.h"
#include <setjmp.h>
#include <sys/types.h>
#include <unistd.h>

__attribute__((export_name("__abi_version")))
unsigned __abi_version(void) { return WASM_POSIX_ABI_VERSION; }

extern int process_value(void);

__attribute__((weak, visibility("default"), noinline))
int plugin_default_binding(void) { return 7; }

__attribute__((weak, visibility("default"), noinline))
int plugin_preempted_binding(void) { return 11; }

static int (*volatile default_binding)(void);
static int (*volatile preempted_binding)(void);

__attribute__((visibility("default")))
int (*plugin_default_address(void))(void)
{
    return &plugin_default_binding;
}

__attribute__((noinline))
static void plugin_longjmp(jmp_buf saved)
{
    longjmp(saved, 17);
}

#ifdef PROCESS_DYNSYM_NEEDED
extern int dependency_value(void);
extern int dependency_data;

static int (*volatile dependency_slot)(void);
static int *volatile dependency_address;
#endif

__attribute__((visibility("hidden"), export_name("plugin_value")))
int plugin_value(int additional)
{
    return process_value() + additional;
}

__attribute__((visibility("default")))
int (*plugin_address(void))(int)
{
    return &plugin_value;
}

__attribute__((visibility("default")))
pid_t plugin_fork(void)
{
    volatile int preserved = process_value();
    default_binding = plugin_default_binding;
    preempted_binding = plugin_preempted_binding;
#ifdef PROCESS_DYNSYM_NEEDED
    dependency_slot = dependency_value;
    dependency_address = &dependency_data;
#endif
    pid_t child = fork();
    if (plugin_default_binding() != 7 || default_binding() != 7 ||
        plugin_preempted_binding() != 13 || preempted_binding() != 13)
        _exit(27);
#ifdef PROCESS_DYNSYM_NEEDED
    /* Re-enter the provider from inside the consumer's restored frame.
     * Exercise the direct import and both kinds of GOT binding. */
    if (child == 0 && (dependency_value() != 19 || dependency_slot() != 19 ||
                       *dependency_address != 19))
        _exit(23);
#endif
    return preserved == 42 ? child : -1;
}

__attribute__((visibility("default")))
int plugin_setjmp(void)
{
    jmp_buf saved;
    int result = setjmp(saved);
    if (!result) plugin_longjmp(saved);
    return result;
}

extern int process_data;

__attribute__((visibility("default")))
int (*plugin_import_address(void))(void)
{
    return &process_value;
}

__attribute__((visibility("default")))
int *plugin_data_address(void)
{
    return &process_data;
}
