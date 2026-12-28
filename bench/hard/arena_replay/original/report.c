#include <stdio.h>
#include <string.h>

#include "report.h"

void report_stats(const arena_t *a)
{
    long long used = 0, avail = 0, largest = 0;
    size_t holes = 0;
    for (size_t i = 0; i < a->count; i++) {
        const block_t *b = &a->blocks[i];
        if (b->used) {
            used += b->size;
        } else {
            avail += b->size;
            holes++;
            if (b->size > largest)
                largest = b->size;
        }
    }
    printf("used %lld free %lld blocks %zu largest %lld\n", used, avail, holes, largest);
}

void report_tag(const arena_t *a, const char *tag)
{
    long long bytes = 0;
    size_t n = 0;
    for (size_t i = 0; i < a->count; i++) {
        if (a->blocks[i].used && strcmp(a->blocks[i].tag, tag) == 0) {
            bytes += a->blocks[i].size;
            n++;
        }
    }
    printf("TAG %s %zu %lld\n", tag, n, bytes);
}

void report_at(const arena_t *a, long long addr)
{
    long i = arena_at(a, addr);
    if (i < 0) {
        printf("ERR at range\n");
        return;
    }
    const block_t *b = &a->blocks[i];
    if (b->used)
        printf("AT %lld %d +%lld\n", addr, b->id, addr - b->start);
    else
        printf("AT %lld free %lld %lld\n", addr, b->start, b->size);
}

void report_free_tag(arena_t *a, const char *tag)
{
    long long bytes = 0;
    size_t n = 0;
    for (size_t i = 0; i < a->count;) {
        if (a->blocks[i].used && strcmp(a->blocks[i].tag, tag) == 0) {
            bytes += a->blocks[i].size;
            n++;
            arena_free_at(a, i);
            i = 0;
        } else {
            i++;
        }
    }
    printf("TFREED %s %zu %lld\n", tag, n, bytes);
}
