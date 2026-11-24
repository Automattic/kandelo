/* Test getauxval for the auxiliary vector entries Kandelo's libc provides. */

#include <errno.h>
#include <sys/auxv.h>
#include <unistd.h>

#include "../basic.h"

int main(void)
{
	errno = 0;
	unsigned long page_size = getauxval(AT_PAGESZ);
	if ( errno )
		err(1, "getauxval(AT_PAGESZ)");
	if ( page_size == 0 || page_size != (unsigned long) sysconf(_SC_PAGESIZE) )
		errx(1, "AT_PAGESZ %lu differs from sysconf(_SC_PAGESIZE) %ld",
		     page_size, sysconf(_SC_PAGESIZE));
	if ( page_size != (unsigned long) getpagesize() )
		errx(1, "AT_PAGESZ %lu differs from getpagesize() %d",
		     page_size, getpagesize());
	errno = 0;
	unsigned long clock_ticks = getauxval(AT_CLKTCK);
	if ( errno || clock_ticks != (unsigned long) sysconf(_SC_CLK_TCK) )
		errx(1, "AT_CLKTCK %lu differs from sysconf(_SC_CLK_TCK) %ld",
		     clock_ticks, sysconf(_SC_CLK_TCK));
	errno = 0;
	if ( getauxval(AT_SYSINFO_EHDR) != 0 || errno != ENOENT )
		errx(1, "getauxval(AT_SYSINFO_EHDR) did not report ENOENT");
	return 0;
}
