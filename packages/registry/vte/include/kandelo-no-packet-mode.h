/* Kandelo's kernel does not implement TIOCPKT, the BSD request for packet
 * mode on a pseudo-terminal, although musl's <sys/ioctl.h> defines it. VTE
 * decides at compile time: with the macro it refuses to open a terminal when
 * the request fails, and without it reads plain output. The build includes
 * this file first, so that VTE takes the second path. */
#include <sys/ioctl.h>
#undef TIOCPKT
