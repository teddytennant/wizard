/* arena-replay: replay an allocation trace read from stdin.
 *
 *   ARENA capacity            first line
 *   a id size align [tag]     allocate
 *   f id                      free
 *   r id size                 resize
 *   p first|best|worst        change the placement policy
 *   t tag                     free everything under a tag
 *   g tag                     how much a tag holds
 *   q addr                    what is at an address
 *   s                         overall statistics
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "arena.h"
#include "report.h"

static int power_of_two(long long x)
{
    return x > 0 && (x & (x - 1)) == 0;
}

static void do_alloc(arena_t *a, const char *line)
{
    int id;
    long long size, align;
    char tag[TAG_MAX + 1] = "-";
    if (sscanf(line, "a %d %lld %lld %15s", &id, &size, &align, tag) < 3) {
        printf("ERR syntax\n");
        return;
    }
    if (id <= 0 || size <= 0 || size > a->capacity || !power_of_two(align) || align > ALIGN_MAX) {
        printf("ERR %d bad\n", id);
        return;
    }
    if (arena_find(a, id) >= 0) {
        printf("ERR %d dup\n", id);
        return;
    }
    long i = arena_alloc(a, id, size, align, tag);
    if (i < 0)
        printf("FAIL %d\n", id);
    else
        printf("OK %d %lld\n", id, a->blocks[i].start);
}

static void do_free(arena_t *a, const char *line)
{
    int id;
    if (sscanf(line, "f %d", &id) != 1) {
        printf("ERR syntax\n");
        return;
    }
    long i = arena_find(a, id);
    if (i < 0) {
        printf("ERR %d unknown\n", id);
        return;
    }
    printf("FREED %d %lld\n", id, a->blocks[i].size);
    arena_free_at(a, (size_t)i);
}

static void do_resize(arena_t *a, const char *line)
{
    int id, moved;
    long long size;
    if (sscanf(line, "r %d %lld", &id, &size) != 2) {
        printf("ERR syntax\n");
        return;
    }
    long i = arena_find(a, id);
    if (i < 0) {
        printf("ERR %d unknown\n", id);
        return;
    }
    if (size <= 0 || size > a->capacity) {
        printf("ERR %d bad\n", id);
        return;
    }
    long j = arena_resize(a, (size_t)i, size, &moved);
    if (j < 0)
        printf("FAIL %d\n", id);
    else
        printf("%s %d %lld\n", moved ? "MOVED" : "OK", id, a->blocks[j].start);
}

static void do_policy(arena_t *a, const char *line)
{
    char name[8] = "";
    sscanf(line, "p %7s", name);
    if (strcmp(name, "first") == 0)
        a->policy = FIRST_FIT;
    else if (strcmp(name, "best") == 0)
        a->policy = BEST_FIT;
    else if (strcmp(name, "worst") == 0)
        a->policy = WORST_FIT;
    else
        printf("ERR syntax\n");
}

int main(void)
{
    char line[128];
    long long capacity;
    arena_t a;

    if (!fgets(line, sizeof line, stdin) || sscanf(line, "ARENA %lld", &capacity) != 1 || capacity <= 0) {
        fprintf(stderr, "expected: ARENA capacity\n");
        return 1;
    }
    arena_init(&a, capacity);

    while (fgets(line, sizeof line, stdin)) {
        char tag[TAG_MAX + 1];
        long long addr;
        line[strcspn(line, "\n")] = '\0';
        if (line[0] == '\0')
            continue;
        if (line[0] == 'a' && line[1] == ' ')
            do_alloc(&a, line);
        else if (line[0] == 'f' && line[1] == ' ')
            do_free(&a, line);
        else if (line[0] == 'r' && line[1] == ' ')
            do_resize(&a, line);
        else if (line[0] == 'p' && line[1] == ' ')
            do_policy(&a, line);
        else if (sscanf(line, "t %15s", tag) == 1)
            report_free_tag(&a, tag);
        else if (sscanf(line, "g %15s", tag) == 1)
            report_tag(&a, tag);
        else if (sscanf(line, "q %lld", &addr) == 1)
            report_at(&a, addr);
        else if (strcmp(line, "s") == 0)
            report_stats(&a);
        else
            printf("ERR syntax\n");
        fflush(stdout);
    }
    arena_release(&a);
    return 0;
}
