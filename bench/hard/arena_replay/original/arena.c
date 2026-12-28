#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "arena.h"

static void reserve(arena_t *a, size_t need)
{
    if (need <= a->cap)
        return;
    while (a->cap < need)
        a->cap = a->cap ? a->cap * 2 : 16;
    a->blocks = realloc(a->blocks, a->cap * sizeof *a->blocks);
    if (!a->blocks) {
        perror("realloc");
        exit(2);
    }
}

static void insert_at(arena_t *a, size_t i, block_t b)
{
    reserve(a, a->count + 1);
    memmove(a->blocks + i + 1, a->blocks + i, (a->count - i) * sizeof b);
    a->blocks[i] = b;
    a->count++;
}

static void remove_at(arena_t *a, size_t i)
{
    memmove(a->blocks + i, a->blocks + i + 1, (a->count - i - 1) * sizeof *a->blocks);
    a->count--;
}

static block_t free_block(long long start, long long size)
{
    block_t b;
    memset(&b, 0, sizeof b);
    b.start = start;
    b.size = size;
    return b;
}

void arena_init(arena_t *a, long long capacity)
{
    memset(a, 0, sizeof *a);
    a->capacity = capacity;
    insert_at(a, 0, free_block(0, capacity));
}

void arena_release(arena_t *a)
{
    free(a->blocks);
}

long arena_find(const arena_t *a, int id)
{
    for (size_t i = 0; i < a->count; i++)
        if (a->blocks[i].used && a->blocks[i].id == id)
            return (long)i;
    return -1;
}

static long long round_up(long long x, long long align)
{
    return (x + align - 1) / align * align;
}

static int fits(const block_t *b, long long size, long long align)
{
    return !b->used && round_up(b->start, align) + size <= b->start + b->size;
}

/* First fit takes the lowest address; best fit the smallest block that will
 * do; worst fit the largest. Ties go to the lowest address. */
static long choose(const arena_t *a, long long size, long long align)
{
    long pick = -1;
    for (size_t i = 0; i < a->count; i++) {
        const block_t *b = &a->blocks[i];
        if (!fits(b, size, align))
            continue;
        if (a->policy == FIRST_FIT)
            return (long)i;
        if (pick < 0)
            pick = (long)i;
        else if (a->policy == BEST_FIT && b->size < a->blocks[pick].size)
            pick = (long)i;
        else if (a->policy == WORST_FIT && b->size > a->blocks[pick].size)
            pick = (long)i;
    }
    return pick;
}

long arena_alloc(arena_t *a, int id, long long size, long long align, const char *tag)
{
    long i = choose(a, size, align);
    if (i < 0)
        return -1;
    block_t hole = a->blocks[i];
    long long at = round_up(hole.start, align);
    long long front = at - hole.start;
    long long back = hole.start + hole.size - (at + size);

    block_t b = free_block(at, size);
    b.used = 1;
    b.id = id;
    b.align = align;
    snprintf(b.tag, sizeof b.tag, "%s", tag);

    a->blocks[i] = b;
    if (back > 0)
        insert_at(a, i + 1, free_block(at + size, back));
    if (front > 0) {
        insert_at(a, i, free_block(hole.start, front));
        i++;
    }
    return i;
}

void arena_free_at(arena_t *a, size_t i)
{
    a->blocks[i] = free_block(a->blocks[i].start, a->blocks[i].size);
    if (i + 1 < a->count && !a->blocks[i + 1].used) {
        a->blocks[i].size += a->blocks[i + 1].size;
        remove_at(a, i + 1);
    }
    if (i > 0 && !a->blocks[i - 1].used) {
        a->blocks[i - 1].size += a->blocks[i].size;
        remove_at(a, i);
    }
}

long arena_resize(arena_t *a, size_t i, long long size, int *moved)
{
    block_t old = a->blocks[i];
    int next_free = i + 1 < a->count && !a->blocks[i + 1].used;
    *moved = 0;
    if (size <= old.size) {
        long long spare = old.size - size;
        if (spare == 0)
            return (long)i;
        a->blocks[i].size = size;
        if (next_free) {
            a->blocks[i + 1].start -= spare;
            a->blocks[i + 1].size += spare;
        } else {
            insert_at(a, i + 1, free_block(old.start + size, spare));
        }
        return (long)i;
    }
    long long more = size - old.size;
    if (next_free && a->blocks[i + 1].size >= more) {
        a->blocks[i].size = size;
        a->blocks[i + 1].start += more;
        a->blocks[i + 1].size -= more;
        if (a->blocks[i + 1].size == 0)
            remove_at(a, i + 1);
        return (long)i;
    }
    /* Move it. The old block is still occupied while the new home is chosen. */
    long j = arena_alloc(a, old.id, size, old.align, old.tag);
    if (j < 0)
        return -1;
    for (size_t k = 0; k < a->count; k++) {
        if (a->blocks[k].used && a->blocks[k].start == old.start) {
            arena_free_at(a, k);
            break;
        }
    }
    *moved = 1;
    return arena_find(a, old.id);
}

long arena_at(const arena_t *a, long long addr)
{
    for (size_t i = 0; i < a->count; i++)
        if (addr >= a->blocks[i].start && addr < a->blocks[i].start + a->blocks[i].size)
            return (long)i;
    return -1;
}
