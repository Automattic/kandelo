/*
 * The flags of open(), without its declaration, for headers that POSIX.1-2024
 * has define some of them.
 *
 * WHY not <fcntl.h>, which POSIX also allows: no other system does that, and
 * programs that include <stdlib.h> have variables of their own named open.
 */
#ifndef _BITS_OPEN_FLAGS_H
#define _BITS_OPEN_FLAGS_H

#include <bits/fcntl.h>

#define O_RDONLY  00
#define O_WRONLY  01
#define O_RDWR    02

#define O_CLOFORK 040000000

#endif
