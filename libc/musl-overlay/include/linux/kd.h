/*
 * Minimal <linux/kd.h> for kandelo.
 *
 * fbDOOM (and similar software for a virtual terminal) calls KDGKBTYPE to
 * detect the keyboard type, then KDSKBMODE to read key codes instead of
 * characters. The kernel reports a 101-key keyboard. The mode belongs to
 * the terminal, and takes effect while a program of that terminal owns
 * /dev/fb0.
 *
 * Any change here is part of the kernel ABI — bump ABI_VERSION.
 */
#ifndef _LINUX_KD_H
#define _LINUX_KD_H 1

/* KDGKBTYPE — get keyboard type. Result is a single byte. */
#define KDGKBTYPE  0x4B33
/* KDGKBMODE / KDSKBMODE — get/set keyboard mode. */
#define KDGKBMODE  0x4B44
#define KDSKBMODE  0x4B45

/* Keyboard type values (KDGKBTYPE results). */
#define KB_84      0x01
#define KB_101     0x02

/* Keyboard mode values (KDSKBMODE arguments). */
#define K_RAW       0x00
#define K_XLATE     0x01
#define K_MEDIUMRAW 0x02
#define K_UNICODE   0x03
#define K_OFF       0x04

#endif /* _LINUX_KD_H */
