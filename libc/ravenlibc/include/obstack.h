/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original declaration header for the stack-like object allocator.
 * The record, the public operation names and the allocation-callback contract
 * are the published GNU interface; the semantics were read from the GNU C
 * library obstack.h for reference only.  No LGPL text is copied.  The record
 * is private to this implementation, so the header and the libc functions
 * are built from the same field list.
 */
#ifndef _OBSTACK_H
#define _OBSTACK_H

#include <sys/cdefs.h>
#include <stdarg.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>

struct _obstack_chunk {
	char *limit;
	struct _obstack_chunk *prev;
	char contents[1];
};

struct obstack {
	long chunk_size;
	struct _obstack_chunk *chunk;
	char *object_base;
	char *next_free;
	char *chunk_limit;
	union {
		long i;
		void *p;
	} temp;
	int alignment_mask;
	struct _obstack_chunk *(*chunkfun)(void *, long);
	void (*freefun)(void *, struct _obstack_chunk *);
	void *extra_arg;
	unsigned use_extra_arg:1;
	unsigned maybe_empty_object:1;
	unsigned alloc_failed:1;
};

__BEGIN_DECLS

void _obstack_newchunk(struct obstack *, int);
int _obstack_begin(struct obstack *, int, int, void *(*)(long), void (*)(void *));
int _obstack_begin_1(struct obstack *, int, int,
    void *(*)(void *, long), void (*)(void *, struct _obstack_chunk *), void *);
int _obstack_memory_used(struct obstack *);
void _obstack_free(struct obstack *, void *);

void *obstack_alloc(struct obstack *, int);
void *obstack_copy(struct obstack *, const void *, int);
void *obstack_copy0(struct obstack *, const void *, int);
void *obstack_finish(struct obstack *);
void obstack_free(struct obstack *, void *);
int obstack_printf(struct obstack *, const char *, ...);
int obstack_vprintf(struct obstack *, const char *, va_list);

extern void (*obstack_alloc_failed_handler)(void);
extern int obstack_exit_failure;

__END_DECLS

static __inline__ void *obstack_default_chunk_alloc(long size)
{
	return malloc((size_t)size);
}

#define obstack_chunk_alloc	obstack_default_chunk_alloc
#define obstack_chunk_free	free

#define obstack_init(h) \
	_obstack_begin((h), 0, 0, obstack_chunk_alloc, obstack_chunk_free)

#define obstack_begin(h, size) \
	_obstack_begin((h), (size), 0, obstack_chunk_alloc, obstack_chunk_free)

#define obstack_specify_allocation(h, size, alignment, chunkfun, freefun) \
	_obstack_begin((h), (size), (alignment), (chunkfun), (freefun))

#define obstack_specify_allocation_with_arg(h, size, alignment, chunkfun, freefun, arg) \
	_obstack_begin_1((h), (size), (alignment), (chunkfun), (freefun), (arg))

#define obstack_base(h)		((void *)(h)->object_base)
#define obstack_next_free(h)	((void *)(h)->next_free)
#define obstack_chunk_size(h)	((h)->chunk_size)
#define obstack_alignment_mask(h) ((h)->alignment_mask)
#define obstack_memory_used(h)	_obstack_memory_used(h)

#define obstack_object_size(h) \
	((size_t)((h)->next_free - (h)->object_base))

#define obstack_room(h) \
	((size_t)((h)->chunk_limit - (h)->next_free))

#define obstack_make_room(h, length) \
	((size_t)(length) > obstack_room(h) ? \
	    (_obstack_newchunk((h), (int)(length)), (void)0) : (void)0)

#define obstack_1grow_fast(h, achar)	(*((h)->next_free)++ = (char)(achar))
#define obstack_blank_fast(h, length)	((h)->next_free += (length))

#define obstack_grow(h, where, length) \
	(obstack_make_room((h), (length)), \
	 memcpy((h)->next_free, (where), (size_t)(length)), \
	 (h)->next_free += (length))

#define obstack_grow0(h, where, length) \
	(obstack_make_room((h), (length) + 1), \
	 memcpy((h)->next_free, (where), (size_t)(length)), \
	 (h)->next_free += (length), \
	 *((h)->next_free)++ = '\0')

#define obstack_1grow(h, datum) \
	(obstack_make_room((h), 1), \
	 *((h)->next_free)++ = (char)(datum))

#define obstack_blank(h, length) \
	(obstack_make_room((h), (length)), \
	 (h)->next_free += (length))

#endif /* _OBSTACK_H */
