/* A simulated memory arena: a row of blocks, each either free or owned by
 * one allocation. Nothing is stored in the arena itself. */
#ifndef ARENA_H
#define ARENA_H

#include <stddef.h>

#define TAG_MAX 15
#define ALIGN_MAX 4096

typedef enum { FIRST_FIT, BEST_FIT, WORST_FIT } policy_t;

typedef struct {
    long long start;
    long long size;
    int used;
    int id;                /* owner, when used */
    long long align;       /* alignment asked for, when used */
    char tag[TAG_MAX + 1]; /* "-" when the caller gave none */
} block_t;

typedef struct {
    block_t *blocks; /* sorted by start, covering [0, capacity) */
    size_t count;
    size_t cap;
    long long capacity;
    policy_t policy;
} arena_t;

void arena_init(arena_t *a, long long capacity);
void arena_release(arena_t *a);

/* Index of the block owned by id, or -1. */
long arena_find(const arena_t *a, int id);

/* Carve size bytes at the given alignment out of a free block chosen by the
 * current policy. Returns the index of the new used block, or -1. */
long arena_alloc(arena_t *a, int id, long long size, long long align, const char *tag);

/* Free the used block at index i and merge it with free neighbours. */
void arena_free_at(arena_t *a, size_t i);

/* Resize the block at index i. Returns its index afterwards, or -1 (and
 * changes nothing) when there is no room. *moved says whether it moved. */
long arena_resize(arena_t *a, size_t i, long long size, int *moved);

/* Index of the block covering addr, or -1. */
long arena_at(const arena_t *a, long long addr);

#endif
