/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original compatibility header for the serial-port configuration
 * requests the setserial applet uses.  The request numbers are the published
 * Linux ABI facts; no UAPI text is copied.
 */
#ifndef _LINUX_SERIAL_H
#define _LINUX_SERIAL_H

struct serial_struct {
	int		type;
	int		line;
	unsigned int	port;
	int		irq;
	int		flags;
	int		xmit_fifo_size;
	int		custom_divisor;
	int		baud_base;
	unsigned short	close_delay;
	char		io_type;
	char		reserved_char[1];
	int		hub6;
	unsigned short	closing_wait;
	unsigned short	closing_wait2;
	unsigned char	*iomem_base;
	unsigned short	iomem_reg_shift;
	unsigned int	port_high;
	unsigned long	iomap_base;
};

#define TIOCGSERIAL	0x541E
#define TIOCSSERIAL	0x541F
#define TIOCSERCONFIG	0x5453
#define TIOCMIWAIT	0x545C
#define TIOCGICOUNT	0x545D

#endif /* _LINUX_SERIAL_H */
