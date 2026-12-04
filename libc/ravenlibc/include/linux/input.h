/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original compatibility header for the input-event character
 * device ABI used by the sanitizer runtime.  The record layouts, event type
 * numbers and ioctl request formulas are the published Linux UAPI ABI facts;
 * no UAPI text is copied.
 */
#ifndef _LINUX_INPUT_H
#define _LINUX_INPUT_H

#include <sys/ioctl.h>
#include <sys/time.h>
#include <linux/types.h>

#define EV_VERSION		0x010001

#define EV_SYN			0x00
#define EV_KEY			0x01
#define EV_REL			0x02
#define EV_ABS			0x03
#define EV_MSC			0x04
#define EV_SW			0x05
#define EV_LED			0x11
#define EV_SND			0x12
#define EV_REP			0x14
#define EV_FF			0x15
#define EV_PWR			0x16
#define EV_FF_STATUS		0x17
#define EV_MAX			0x1f

#define SYN_REPORT		0
#define SYN_CONFIG		1
#define SYN_MT_REPORT		2
#define SYN_DROPPED		3

#define ABS_MAX			0x3f

/* One event read from an input device. */
struct input_event {
	struct timeval time;
	__u16 type;
	__u16 code;
	__s32 value;
};

/* Bus, vendor, product and version of the reporting device. */
struct input_id {
	__u16 bustype;
	__u16 vendor;
	__u16 product;
	__u16 version;
};

/* Axis range and calibration read or written with EVIOCGABS/EVIOCSABS. */
struct input_absinfo {
	__s32 value;
	__s32 minimum;
	__s32 maximum;
	__s32 fuzz;
	__s32 flat;
	__s32 resolution;
};

#define INPUT_KEYMAP_BY_INDEX	(1 << 0)

/* Key-code mapping record read or written with EVIOCGKEYCODE/EVIOCSKEYCODE. */
struct input_keymap_entry {
	__u8 flags;
	__u8 len;
	__u16 index;
	__u32 keycode;
	__u8 scancode[32];
};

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
		struct ff_condition_effect condition[2];
		struct ff_rumble_effect rumble;
	} u;
};

#define EVIOCGVERSION		_IOR('E', 0x01, int)
#define EVIOCGID		_IOR('E', 0x02, struct input_id)
#define EVIOCGREP		_IOR('E', 0x03, unsigned int[2])
#define EVIOCSREP		_IOW('E', 0x03, unsigned int[2])
#define EVIOCGKEYCODE		_IOR('E', 0x04, unsigned int[2])
#define EVIOCGKEYCODE_V2	_IOR('E', 0x04, struct input_keymap_entry)
#define EVIOCSKEYCODE		_IOW('E', 0x04, unsigned int[2])
#define EVIOCSKEYCODE_V2	_IOW('E', 0x04, struct input_keymap_entry)
#define EVIOCGNAME(len)		_IOC(IOC_OUT, 'E', 0x06, len)
#define EVIOCGPHYS(len)		_IOC(IOC_OUT, 'E', 0x07, len)
#define EVIOCGUNIQ(len)		_IOC(IOC_OUT, 'E', 0x08, len)
#define EVIOCGPROP(len)		_IOC(IOC_OUT, 'E', 0x09, len)
#define EVIOCGKEY(len)		_IOC(IOC_OUT, 'E', 0x18, len)
#define EVIOCGLED(len)		_IOC(IOC_OUT, 'E', 0x19, len)
#define EVIOCGSND(len)		_IOC(IOC_OUT, 'E', 0x1a, len)
#define EVIOCGSW(len)		_IOC(IOC_OUT, 'E', 0x1b, len)
#define EVIOCGBIT(ev, len)	_IOC(IOC_OUT, 'E', 0x20 + (ev), len)
#define EVIOCGABS(abs)		_IOR('E', 0x40 + (abs), struct input_absinfo)
#define EVIOCSABS(abs)		_IOW('E', 0xc0 + (abs), struct input_absinfo)
#define EVIOCSFF		_IOW('E', 0x80, struct ff_effect)
#define EVIOCRMFF		_IOW('E', 0x81, int)
#define EVIOCGEFFECTS		_IOR('E', 0x84, int)
#define EVIOCGRAB		_IOW('E', 0x90, int)
#define EVIOCREVOKE		_IOW('E', 0x91, int)

#endif /* _LINUX_INPUT_H */
