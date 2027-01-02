/*
 * Kandelo <linux/input.h>. The full evdev *code* vocabulary lives in the
 * verbatim <linux/input-event-codes.h> (vendored from Linux UAPI so any
 * evdev consumer — e.g. SDL's Linux input backend — compiles). This file
 * carries the marshalled structs, the bus-type IDs, and the `EVIOC*`
 * ioctl numbers. `struct input_event` uses kandelo's wasm32-musl layout
 * (see crates/shared/src/lib.rs::input::KandeloInputEvent).
 *
 * The kernel only *implements* a subset of the evdev surface at runtime:
 * a keyboard and a pointer, and the read-only EVIOCG* queries grouped
 * below with what each returns. Every other 'E' request returns ENOTTY,
 * and no device reports EV_FF, the force-feedback event type.
 *
 * Any change to the struct/ioctl marshalling here is part of the kernel
 * ABI — bump ABI_VERSION.
 */
#ifndef _LINUX_INPUT_H
#define _LINUX_INPUT_H 1

#include <linux/input-event-codes.h>
#include <stdint.h>
#include <sys/ioctl.h>
#include <sys/time.h>

/* Linux UAPI naming. Defined inline rather than dragging in a separate
 * <linux/types.h> stub. Guard each so a parent project that already
 * defines them via its own <linux/types.h> doesn't see a redefinition. */
#ifndef __u8
typedef uint8_t  __u8;
#endif
#ifndef __u16
typedef uint16_t __u16;
#endif
#ifndef __u32
typedef uint32_t __u32;
#endif
#ifndef __u64
typedef unsigned long long __u64;
#endif
#ifndef __s8
typedef int8_t   __s8;
#endif
#ifndef __s16
typedef int16_t  __s16;
#endif
#ifndef __s32
typedef int32_t  __s32;
#endif

/* `struct input_event` on wasm32-musl. Total 24 bytes:
 *   struct timeval (i64 tv_sec + i32 tv_usec + 4B trailing pad to
 *                   re-align to 8) = 16 bytes,
 *   __u16 type + __u16 code + __s32 value                          = 8.
 * Matches `shared::input::KandeloInputEvent`. */
struct input_event {
    struct timeval time;
    __u16 type;
    __u16 code;
    __s32 value;
};
#define input_event_sec  time.tv_sec
#define input_event_usec time.tv_usec

/* What EVIOCGVERSION returns. */
#define EV_VERSION 0x010001

/* Returned by EVIOCGID. Total 8 bytes. */
struct input_id {
    __u16 bustype;
    __u16 vendor;
    __u16 product;
    __u16 version;
};

/* Bus types (struct input_id.bustype). Verbatim from <linux/input.h>;
 * kandelo's virtual devices report BUS_VIRTUAL. Upstream keeps these in
 * input.h (not input-event-codes.h), so they live here. */
#define BUS_PCI			0x01
#define BUS_ISAPNP		0x02
#define BUS_USB			0x03
#define BUS_HIL			0x04
#define BUS_BLUETOOTH		0x05
#define BUS_VIRTUAL		0x06

#define BUS_ISA			0x10
#define BUS_I8042		0x11
#define BUS_XTKBD		0x12
#define BUS_RS232		0x13
#define BUS_GAMEPORT		0x14
#define BUS_PARPORT		0x15
#define BUS_AMIGA		0x16
#define BUS_ADB			0x17
#define BUS_I2C			0x18
#define BUS_HOST		0x19
#define BUS_GSC			0x1A
#define BUS_ATARI		0x1B
#define BUS_SPI			0x1C
#define BUS_RMI			0x1D
#define BUS_CEC			0x1E
#define BUS_INTEL_ISHTP		0x1F
#define BUS_AMD_SFH		0x20
#define BUS_SDW			0x21

/* MT_TOOL types: the values an ABS_MT_TOOL_TYPE event carries. Verbatim
 * from <linux/input.h>, where upstream keeps them beside the bus types.
 * They are data for multitouch consumers (e.g. Qt's evdev touch handler)
 * to compile against; kandelo's keyboard and pointer devices report no
 * EV_ABS multitouch axes, so the kernel never emits ABS_MT_TOOL_TYPE. */
#define MT_TOOL_FINGER		0x00
#define MT_TOOL_PEN		0x01
#define MT_TOOL_PALM		0x02
#define MT_TOOL_DIAL		0x0a
#define MT_TOOL_MAX		0x0f

/* Returned by EVIOCGABS(axis). Total 24 bytes. The kernel reports
 * `maximum = canvas_dim - 1`, `resolution = 1` unit per pixel; other
 * fields are zero. */
struct input_absinfo {
    __s32 value;
    __s32 minimum;
    __s32 maximum;
    __s32 fuzz;
    __s32 flat;
    __s32 resolution;
};

/* --- ioctl numbers ('E' magic, Linux UAPI verbatim) ------------------
 *
 * The kernel A3 dispatch matches on (dir, magic, nr); the `size` field
 * (bits 16..29) is informational on the userspace side — the kernel
 * re-computes the buffer length from `size` at dispatch time. */

/* Kandelo's kernel implements these queries (crates/runtime-core/src/
 * syscalls.rs, handle_input_ioctl):
 *   EVIOCGVERSION  0x010001.
 *   EVIOCGID       BUS_VIRTUAL with the device's vendor/product/version.
 *   EVIOCGNAME     the device name, NUL-terminated, cut to `len`.
 *   EVIOCGBIT      the device's capability bitmap for event type `ev`.
 *   EVIOCGABS      ABS_X/ABS_Y on the pointer only; any other axis, or
 *                  the keyboard, is ENOTTY.
 *   EVIOCGKEY      the device's pressed-key bitmap.
 *   EVIOCGLED, EVIOCGSW, EVIOCGPROP
 *                  an all-zero bitmap: no LEDs, switches or input
 *                  properties are modeled.
 *   EVIOCGPHYS, EVIOCGUNIQ
 *                  ENOENT (unset), which libevdev accepts. */
#define EVIOCGVERSION       _IOR('E', 0x01, int)
#define EVIOCGID            _IOR('E', 0x02, struct input_id)
#define EVIOCGNAME(len)     _IOC(_IOC_READ, 'E', 0x06, len)
#define EVIOCGPHYS(len)     _IOC(_IOC_READ, 'E', 0x07, len)
#define EVIOCGUNIQ(len)     _IOC(_IOC_READ, 'E', 0x08, len)
#define EVIOCGPROP(len)     _IOC(_IOC_READ, 'E', 0x09, len)
#define EVIOCGKEY(len)      _IOC(_IOC_READ, 'E', 0x18, len)
#define EVIOCGLED(len)      _IOC(_IOC_READ, 'E', 0x19, len)
#define EVIOCGSW(len)       _IOC(_IOC_READ, 'E', 0x1b, len)
#define EVIOCGBIT(ev, len)  _IOC(_IOC_READ, 'E', 0x20 + (ev), len)
#define EVIOCGABS(abs)      _IOR('E', 0x40 + (abs), struct input_absinfo)

/* Defined so evdev consumers (e.g. SDL's Linux input backend) compile
 * against the full ioctl vocabulary. Values are Linux UAPI verbatim. The
 * kernel does not implement these and returns ENOTTY at runtime; a
 * portable consumer treats ENOTTY as "unsupported" and degrades.
 * EVIOCGRAB is refused on purpose: every reader sees every event, so
 * reporting a grab as held would be false. */
struct input_keymap_entry {
#define INPUT_KEYMAP_BY_INDEX (1 << 0)
    __u8  flags;
    __u8  len;
    __u16 index;
    __u32 keycode;
    __u8  scancode[32];
};

struct input_mask {
    __u32 type;
    __u32 codes_size;
    __u64 codes_ptr;
};

/* Force feedback: effects a game plays on a joystick or a wheel. */
struct ff_replay {
    __u16 length;
    __u16 delay;
};

struct ff_trigger {
    __u16 button;
    __u16 interval;
};

struct ff_envelope {
    __u16 attack_length;
    __u16 attack_level;
    __u16 fade_length;
    __u16 fade_level;
};

struct ff_constant_effect {
    __s16 level;
    struct ff_envelope envelope;
};

struct ff_ramp_effect {
    __s16 start_level;
    __s16 end_level;
    struct ff_envelope envelope;
};

struct ff_condition_effect {
    __u16 right_saturation;
    __u16 left_saturation;
    __s16 right_coeff;
    __s16 left_coeff;
    __u16 deadband;
    __s16 center;
};

struct ff_periodic_effect {
    __u16 waveform;
    __u16 period;
    __s16 magnitude;
    __s16 offset;
    __u16 phase;
    struct ff_envelope envelope;
    __u32 custom_len;
    __s16 *custom_data;
};

struct ff_rumble_effect {
    __u16 strong_magnitude;
    __u16 weak_magnitude;
};

struct ff_haptic_effect {
    __u16 hid_usage;
    __u16 vendor_id;
    __u8  vendor_waveform_page;
    __u16 intensity;
    __u16 repeat_count;
    __u16 retrigger_period;
};

struct ff_effect {
    __u16 type;
    __s16 id;
    __u16 direction;
    struct ff_trigger trigger;
    struct ff_replay replay;
    union {
        struct ff_constant_effect constant;
        struct ff_ramp_effect ramp;
        struct ff_periodic_effect periodic;
        struct ff_condition_effect condition[2]; /* one for each axis */
        struct ff_rumble_effect rumble;
        struct ff_haptic_effect haptic;
    } u;
};

#define FF_STATUS_STOPPED 0x00
#define FF_STATUS_PLAYING 0x01
#define FF_STATUS_MAX     0x01

/* Effect types */
#define FF_HAPTIC         0x4f
#define FF_RUMBLE         0x50
#define FF_PERIODIC       0x51
#define FF_CONSTANT       0x52
#define FF_SPRING         0x53
#define FF_FRICTION       0x54
#define FF_DAMPER         0x55
#define FF_INERTIA        0x56
#define FF_RAMP           0x57
#define FF_EFFECT_MIN     FF_HAPTIC
#define FF_EFFECT_MAX     FF_RAMP

/* Waveforms of periodic effects */
#define FF_SQUARE         0x58
#define FF_TRIANGLE       0x59
#define FF_SINE           0x5a
#define FF_SAW_UP         0x5b
#define FF_SAW_DOWN       0x5c
#define FF_CUSTOM         0x5d
#define FF_WAVEFORM_MIN   FF_SQUARE
#define FF_WAVEFORM_MAX   FF_CUSTOM

/* Properties of the device */
#define FF_GAIN           0x60
#define FF_AUTOCENTER     0x61
#define FF_MAX_EFFECTS    FF_GAIN
#define FF_MAX            0x7f
#define FF_CNT            (FF_MAX + 1)

#define EVIOCGKEYCODE_V2    _IOR('E', 0x04, struct input_keymap_entry)
#define EVIOCSKEYCODE_V2    _IOW('E', 0x04, struct input_keymap_entry)
#define EVIOCSFF            _IOW('E', 0x80, struct ff_effect)
#define EVIOCGMASK          _IOR('E', 0x92, struct input_mask)
#define EVIOCSMASK          _IOW('E', 0x93, struct input_mask)
#define EVIOCGREP           _IOR('E', 0x03, unsigned int[2])
#define EVIOCSREP           _IOW('E', 0x03, unsigned int[2])
#define EVIOCGKEYCODE       _IOR('E', 0x04, unsigned int[2])
#define EVIOCSKEYCODE       _IOW('E', 0x04, unsigned int[2])
#define EVIOCGMTSLOTS(len)  _IOC(_IOC_READ, 'E', 0x0a, len)
#define EVIOCGSND(len)      _IOC(_IOC_READ, 'E', 0x1a, len)
#define EVIOCSABS(abs)      _IOW('E', 0xc0 + (abs), struct input_absinfo)
#define EVIOCRMFF           _IOW('E', 0x81, int)
#define EVIOCGEFFECTS       _IOR('E', 0x84, int)
#define EVIOCGRAB           _IOW('E', 0x90, int)
#define EVIOCREVOKE         _IOW('E', 0x91, int)
#define EVIOCSCLOCKID       _IOW('E', 0xa0, int)

#endif /* _LINUX_INPUT_H */
