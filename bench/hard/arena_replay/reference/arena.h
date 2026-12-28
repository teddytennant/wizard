#ifndef ARENA_H
#define ARENA_H

#include <stddef.h>

#define TAG_MAX 15
#define ALIGN_MAX 4096
#define CLASSES 13

typedef enum { FIRST_FIT, BEST_FIT, WORST_FIT } policy_t;

typedef struct block block_t;

typedef struct {
    block_t *kid[2];
    long long usable[CLASSES]; /* best over the subtree */
    long long size;            /* largest free block in the subtree */
} node_t;

struct block {
    long long start, size, align;
    int used, id;
    unsigned prio;
    char tag[TAG_MAX + 1];
    block_t *prev, *next;       /* neighbours in the arena */
    block_t *tprev, *tnext;     /* others with the same tag */
    node_t t[2];                /* 0: by address, 1: free blocks by size */
};

typedef struct tag {
    char name[TAG_MAX + 1];
    long long bytes;
    size_t count;
    block_t *head;
    struct tag *next;
} tag_t;

typedef struct {
    block_t *root[2]; /* free blocks: by address, by size */
    block_t *taken;   /* used blocks by address, without the sums */
    block_t *ids;        /* open addressing: slot holds a block or NULL */
    block_t **slot;
    size_t nslot, nid;
    tag_t **tags;
    long long capacity, used;
    size_t holes;
    policy_t policy;
} arena_t;

void arena_init(arena_t *a, long long capacity);
void arena_release(arena_t *a);
block_t *arena_find(const arena_t *a, int id);
block_t *arena_alloc(arena_t *a, int id, long long size, long long align, const char *tag);
void arena_free(arena_t *a, block_t *b);
block_t *arena_resize(arena_t *a, block_t *b, long long size, int *moved);
block_t *arena_at(const arena_t *a, long long addr);
tag_t *arena_tag(arena_t *a, const char *name);

#endif
