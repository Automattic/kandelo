/* fma(x, y, 0) rounds x*y once, so a tiny negative product gives -0. musl
 * 1.2.5 added the +0 afterwards, which made it +0. */
#include <math.h>
#include <stdio.h>

int main(void)
{
	volatile double tiny = 0x1p-1000, zero = 0;
	volatile float tinyf = 0x1p-140f, zerof = 0;
	volatile long double tinyl = 0x1p-16000L, zerol = 0;
	double r = fma(tiny, -tiny, zero);
	float rf = fmaf(tinyf, -tinyf, zerof);
	long double rl = fmal(tinyl, -tinyl, zerol);

	if (r != 0 || !signbit(r) || signbit(fma(tiny, tiny, -zero))) {
		printf("fma: %g\n", r);
		return 1;
	}
	if (rf != 0 || !signbit(rf)) {
		printf("fmaf: %g\n", rf);
		return 1;
	}
	if (rl != 0 || !signbit(rl)) {
		printf("fmal: %Lg\n", rl);
		return 1;
	}
	/* A product that is exactly 0 still gives +0 when +0 is added. */
	if (signbit(fma(-zero, tiny, zero))) {
		puts("fma: the sum of -0 and +0 is negative");
		return 1;
	}
	return 0;
}
