/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <sys/cmn_err.h>
#include <sys/kmem.h>
#include <sys/mutex.h>
#include <sys/unr.h>

struct free_range {
	unsigned int first, last;
	struct free_range *next;
};

struct unrhdr {
	struct mtx *lock;
	unsigned int low, high, next;
	struct free_range *free;
};

struct unrhdr *
new_unrhdr(int low, int high, struct mtx *lock)
{
	if (low < 0 || high < low || lock == NULL)
		return NULL;
	struct unrhdr *arena = kmem_zalloc(sizeof (*arena), KM_SLEEP);
	arena->lock = lock;
	arena->low = (unsigned int)low;
	arena->high = (unsigned int)high;
	arena->next = arena->low;
	return arena;
}

void
delete_unrhdr(struct unrhdr *arena)
{
	/* The caller has stopped all arena users. */
	if (arena->free != NULL || arena->next != arena->low) {
		cmn_err(CE_PANIC, "DTrace unit arena still has allocations");
		return;
	}
	kmem_free(arena, sizeof (*arena));
}

int
alloc_unr(struct unrhdr *arena)
{
	struct free_range *consumed = NULL;
	int unit = -1;

	mtx_lock(arena->lock);
	if (arena->free != NULL) {
		struct free_range *range = arena->free;
		unit = (int)range->first++;
		if (range->first > range->last) {
			arena->free = range->next;
			consumed = range;
		}
	} else if (arena->next <= arena->high) {
		unit = (int)arena->next++;
	}
	mtx_unlock(arena->lock);

	kmem_free(consumed, sizeof (*consumed));
	return unit;
}

void
free_unr(struct unrhdr *arena, unsigned int unit)
{
	/* Allocation must succeed before changing the arena. alloc_unr never
	 * needs to obtain storage; the top free run is implicit. */
	struct free_range *spare = kmem_alloc(sizeof (*spare), KM_SLEEP);
	struct free_range *merged = NULL;
	struct free_range *tail = NULL;

	mtx_lock(arena->lock);
	struct free_range **slot = &arena->free;
	while (*slot != NULL && (*slot)->last + 1 < unit)
		slot = &(*slot)->next;

	struct free_range *range = *slot;
	if (unit < arena->low || unit >= arena->next ||
	    (range != NULL && unit >= range->first && unit <= range->last)) {
		mtx_unlock(arena->lock);
		kmem_free(spare, sizeof (*spare));
		cmn_err(CE_PANIC, "DTrace unit %u was not allocated", unit);
		return;
	}

	if (range != NULL && range->last + 1 == unit) {
		range->last = unit;
	} else if (range != NULL && range->first == unit + 1) {
		range->first = unit;
	} else {
		*spare = (struct free_range) { unit, unit, range };
		*slot = range = spare;
		spare = NULL;
	}

	if (range->next != NULL && range->last + 1 == range->next->first) {
		merged = range->next;
		range->last = merged->last;
		range->next = merged->next;
	}
	if (range->last + 1 == arena->next) {
		arena->next = range->first;
		*slot = range->next;
		tail = range;
	}
	mtx_unlock(arena->lock);

	kmem_free(spare, sizeof (*spare));
	kmem_free(merged, sizeof (*merged));
	kmem_free(tail, sizeof (*tail));
}
