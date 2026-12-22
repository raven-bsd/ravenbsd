/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef _RUMP_BWFM_SYS_ENDIAN_H_
#define _RUMP_BWFM_SYS_ENDIAN_H_

#include <stdint.h>

#ifndef _LITTLE_ENDIAN
#define _LITTLE_ENDIAN	1234
#endif
#ifndef _BIG_ENDIAN
#define _BIG_ENDIAN	4321
#endif
#ifndef _BYTE_ORDER
#if __BYTE_ORDER__ == __ORDER_BIG_ENDIAN__
#define _BYTE_ORDER	_BIG_ENDIAN
#else
#define _BYTE_ORDER	_LITTLE_ENDIAN
#endif
#endif

static __inline uint16_t
le16dec(const void *buf)
{
	const uint8_t *p = buf;
	return (uint16_t)p[0] | ((uint16_t)p[1] << 8);
}

static __inline uint32_t
le32dec(const void *buf)
{
	const uint8_t *p = buf;
	return (uint32_t)p[0] | ((uint32_t)p[1] << 8) |
	    ((uint32_t)p[2] << 16) | ((uint32_t)p[3] << 24);
}

static __inline uint64_t
le64dec(const void *buf)
{
	return (uint64_t)le32dec(buf) |
	    ((uint64_t)le32dec((const uint8_t *)buf + 4) << 32);
}

static __inline void
le16enc(void *buf, uint16_t v)
{
	uint8_t *p = buf;
	p[0] = (uint8_t)v;
	p[1] = (uint8_t)(v >> 8);
}

static __inline void
le32enc(void *buf, uint32_t v)
{
	uint8_t *p = buf;
	p[0] = (uint8_t)v;
	p[1] = (uint8_t)(v >> 8);
	p[2] = (uint8_t)(v >> 16);
	p[3] = (uint8_t)(v >> 24);
}

static __inline void
le64enc(void *buf, uint64_t v)
{
	le32enc(buf, (uint32_t)v);
	le32enc((uint8_t *)buf + 4, (uint32_t)(v >> 32));
}

static __inline uint16_t
be16dec(const void *buf)
{
	const uint8_t *p = buf;
	return ((uint16_t)p[0] << 8) | (uint16_t)p[1];
}

static __inline uint32_t
be32dec(const void *buf)
{
	const uint8_t *p = buf;
	return ((uint32_t)p[0] << 24) | ((uint32_t)p[1] << 16) |
	    ((uint32_t)p[2] << 8) | (uint32_t)p[3];
}

static __inline uint64_t
be64dec(const void *buf)
{
	return ((uint64_t)be32dec(buf) << 32) |
	    (uint64_t)be32dec((const uint8_t *)buf + 4);
}

static __inline void
be16enc(void *buf, uint16_t v)
{
	uint8_t *p = buf;
	p[0] = (uint8_t)(v >> 8);
	p[1] = (uint8_t)v;
}

static __inline void
be32enc(void *buf, uint32_t v)
{
	uint8_t *p = buf;
	p[0] = (uint8_t)(v >> 24);
	p[1] = (uint8_t)(v >> 16);
	p[2] = (uint8_t)(v >> 8);
	p[3] = (uint8_t)v;
}

static __inline void
be64enc(void *buf, uint64_t v)
{
	be32enc(buf, (uint32_t)(v >> 32));
	be32enc((uint8_t *)buf + 4, (uint32_t)v);
}

#ifndef htole16
#define htole16(x)	((uint16_t)(x))
#define htole32(x)	((uint32_t)(x))
#define htole64(x)	((uint64_t)(x))
#define le16toh(x)	((uint16_t)(x))
#define le32toh(x)	((uint32_t)(x))
#define le64toh(x)	((uint64_t)(x))
#define htobe16(x)	__builtin_bswap16((uint16_t)(x))
#define htobe32(x)	__builtin_bswap32((uint32_t)(x))
#define htobe64(x)	__builtin_bswap64((uint64_t)(x))
#define be16toh(x)	__builtin_bswap16((uint16_t)(x))
#define be32toh(x)	__builtin_bswap32((uint32_t)(x))
#define be64toh(x)	__builtin_bswap64((uint64_t)(x))
#endif

#endif /* _RUMP_BWFM_SYS_ENDIAN_H_ */
