/*
 * Kandelo <linux/joystick.h>: the Linux joystick ("js") UAPI, so evdev
 * joystick consumers such as SDL's Linux joystick driver compile.
 *
 * Kandelo implements gamepads as evdev devices (/dev/input/event2 and up);
 * it creates no /dev/input/js* nodes. The JSIOC* requests below are
 * therefore never answered with data: on an evdev descriptor the kernel
 * returns ENOTTY, which is how a consumer tells an evdev node from a js
 * one and falls back to the evdev ioctls. The definitions, ioctl numbers
 * and struct layouts are Linux UAPI's.
 */
#ifndef _LINUX_JOYSTICK_H
#define _LINUX_JOYSTICK_H 1

#include <linux/input.h>

#define JS_VERSION		0x020100

/* Types and constants for reading from /dev/input/js*. */
#define JS_EVENT_BUTTON		0x01	/* button pressed/released */
#define JS_EVENT_AXIS		0x02	/* joystick moved */
#define JS_EVENT_INIT		0x80	/* initial state of device */

struct js_event {
	__u32 time;	/* event timestamp in milliseconds */
	__s16 value;	/* value */
	__u8 type;	/* event type */
	__u8 number;	/* axis/button number */
};

/* IOCTL commands for the joystick driver. */
#define JSIOCGVERSION		_IOR('j', 0x01, __u32)
#define JSIOCGAXES		_IOR('j', 0x11, __u8)
#define JSIOCGBUTTONS		_IOR('j', 0x12, __u8)
#define JSIOCGNAME(len)		_IOC(_IOC_READ, 'j', 0x13, len)

#define JSIOCSCORR		_IOW('j', 0x21, struct js_corr)
#define JSIOCGCORR		_IOR('j', 0x22, struct js_corr)

#define JSIOCSAXMAP		_IOW('j', 0x31, __u8[ABS_CNT])
#define JSIOCGAXMAP		_IOR('j', 0x32, __u8[ABS_CNT])
#define JSIOCSBTNMAP		_IOW('j', 0x33, __u16[KEY_MAX - BTN_MISC + 1])
#define JSIOCGBTNMAP		_IOR('j', 0x34, __u16[KEY_MAX - BTN_MISC + 1])

/* Types and constants for get/set correction. */
#define JS_CORR_NONE		0x00	/* returns raw values */
#define JS_CORR_BROKEN		0x01	/* broken line */

struct js_corr {
	__s32 coef[8];
	__s16 prec;
	__u16 type;
};

#endif /* _LINUX_JOYSTICK_H */
