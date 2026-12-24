#include <stdio.h>

#include "report.h"

void report_stats(const arena_t *a)
{
    printf("used %lld free %lld blocks %zu largest %lld\n", a->used, a->capacity - a->used, a->holes,
           a->root[0] ? a->root[0]->t[0].size : 0);
}

void report_tag(const arena_t *a, const char *tag)
{
    tag_t *t = arena_tag((arena_t *)a, tag);
    printf("TAG %s %zu %lld\n", tag, t->count, t->bytes);
}

void report_at(const arena_t *a, long long addr)
{
    const block_t *b = arena_at(a, addr);
    if (!b) {
        printf("ERR at range\n");
        return;
    }
    if (b->used)
        printf("AT %lld %d +%lld\n", addr, b->id, addr - b->start);
    else
        printf("AT %lld free %lld %lld\n", addr, b->start, b->size);
}

void report_free_tag(arena_t *a, const char *tag)
{
    tag_t *t = arena_tag(a, tag);
    long long bytes = t->bytes;
    size_t n = t->count;
    while (t->head)
        arena_free(a, t->head);
    printf("TFREED %s %zu %lld\n", tag, n, bytes);
}
