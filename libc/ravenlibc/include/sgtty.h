/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original declaration header for the legacy terminal interface.
 * The record layout, flag values and ioctl numbers are the published BSD ABI,
 * read from NetBSD sys/sys/ioctl_compat.h and include/sgtty.h @
 * 36eddebcc36cb0775aa2962005b9c05419a6ff01.  No donor text is copied.
 */
#ifndef _SGTTY_H_
#define _SGTTY_H_

#include <sys/cdefs.h>
#include <sys/ioctl.h>

#ifndef _SGTTYB_
#define _SGTTYB_
struct sgttyb {
	char sg_ispeed;
	char sg_ospeed;
	char sg_erase;
	char sg_kill;
	short sg_flags;
};
#endif

struct tchars {
	char t_intrc;
	char t_quitc;
	char t_startc;
	char t_stopc;
	char t_eofc;
	char t_brkc;
};

struct ltchars {
	char t_suspc;
	char t_dsuspc;
	char t_rprntc;
	char t_flushc;
	char t_werasc;
	char t_lnextc;
};

#define TANDEM		0x00000001
#define CBREAK		0x00000002
#define LCASE		0x00000004
#define CRMOD		0x00000010
#define RAW		0x00000020
#define ODDP		0x00000040
#define EVENP		0x00000080

#ifndef TIOCGETP
#define TIOCGETP	_IOR('t', 8, struct sgttyb)
#endif
#ifndef TIOCSETP
#define TIOCSETP	_IOW('t', 9, struct sgttyb)
#endif
#ifndef TIOCSETN
#define TIOCSETN	_IOW('t', 10, struct sgttyb)
#endif
#ifndef TIOCGETC
#define TIOCGETC	_IOR('t', 18, struct tchars)
#endif
#ifndef TIOCSETC
#define TIOCSETC	_IOW('t', 17, struct tchars)
#endif
#ifndef TIOCGLTC
#define TIOCGLTC	_IOR('t', 116, struct ltchars)
#endif
#ifndef TIOCSLTC
#define TIOCSLTC	_IOW('t', 117, struct ltchars)
#endif

__BEGIN_DECLS
int gtty(int, struct sgttyb *);
int stty(int, struct sgttyb *);
__END_DECLS

#endif /* _SGTTY_H_ */
