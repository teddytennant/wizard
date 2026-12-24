/* Questions about the arena as a whole. */
#ifndef REPORT_H
#define REPORT_H

#include "arena.h"

/* "used U free F blocks B largest L": bytes in use, bytes free, number of
 * free blocks, size of the largest free block. */
void report_stats(const arena_t *a);

/* Allocations and bytes currently held under a tag. */
void report_tag(const arena_t *a, const char *tag);

/* What is at an address: an allocation and the offset into it, or a hole. */
void report_at(const arena_t *a, long long addr);

/* Free every allocation carrying a tag and print what was released. */
void report_free_tag(arena_t *a, const char *tag);

#endif
