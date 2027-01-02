/* What the program in main.c needs from walk.c and visit.c as a library. */
#include "abi_constants.h"

__attribute__((export_name("__abi_version"))) unsigned __abi_version(void) {
    return KANDELO_ABI_VERSION;
}
