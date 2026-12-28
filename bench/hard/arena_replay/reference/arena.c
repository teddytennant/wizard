#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#include "arena.h"

#define TAG_BUCKETS (1 << 18)

static void *zalloc(size_t n)
{
    void *p = calloc(1, n);
    if (!p)
        exit(2);
    return p;
}

static long long round_up(long long x, long long align)
{
    return (x + align - 1) & -align;
}

static int before(int k, const block_t *x, const block_t *y)
{
    if (k == 1 && x->size != y->size)
        return x->size < y->size;
    return x->start < y->start;
}

static void pull(int k, block_t *b)
{
    node_t *n = &b->t[k];
    if (b->used)
        return;
    long long end = b->start + b->size;
    for (int c = 0; c < CLASSES; c++) {
        long long u = end - ((b->start + (1LL << c) - 1) & -(1LL << c));
        n->usable[c] = u > 0 ? u : 0;
    }
    n->size = b->size;
    for (int d = 0; d < 2; d++) {
        if (!n->kid[d])
            continue;
        node_t *m = &n->kid[d]->t[k];
        for (int c = 0; c < CLASSES; c++)
            if (m->usable[c] > n->usable[c])
                n->usable[c] = m->usable[c];
        if (m->size > n->size)
            n->size = m->size;
    }
}

static void split(int k, block_t *t, const block_t *key, block_t **l, block_t **r)
{
    if (!t) {
        *l = *r = NULL;
    } else if (before(k, t, key)) {
        *l = t;
        split(k, t->t[k].kid[1], key, &t->t[k].kid[1], r);
        pull(k, t);
    } else {
        *r = t;
        split(k, t->t[k].kid[0], key, l, &t->t[k].kid[0]);
        pull(k, t);
    }
}

static block_t *join(int k, block_t *l, block_t *r)
{
    if (!l)
        return r;
    if (!r)
        return l;
    if (l->prio > r->prio) {
        l->t[k].kid[1] = join(k, l->t[k].kid[1], r);
        pull(k, l);
        return l;
    }
    r->t[k].kid[0] = join(k, l, r->t[k].kid[0]);
    pull(k, r);
    return r;
}

static block_t *insert(int k, block_t *t, block_t *b)
{
    block_t *l, *r;
    split(k, t, b, &l, &r);
    b->t[k].kid[0] = b->t[k].kid[1] = NULL;
    pull(k, b);
    return join(k, join(k, l, b), r);
}

static block_t *erase(int k, block_t *t, block_t *b)
{
    if (t == b)
        return join(k, b->t[k].kid[0], b->t[k].kid[1]);
    int d = !before(k, b, t);
    t->t[k].kid[d] = erase(k, t->t[k].kid[d], b);
    pull(k, t);
    return t;
}

static void attach(arena_t *a, block_t *b)
{
    if (b->used) {
        a->taken = insert(0, a->taken, b);
        return;
    }
    a->root[0] = insert(0, a->root[0], b);
    a->root[1] = insert(1, a->root[1], b);
    a->holes++;
}

static void detach(arena_t *a, block_t *b)
{
    if (b->used) {
        a->taken = erase(0, a->taken, b);
        return;
    }
    a->root[0] = erase(0, a->root[0], b);
    a->root[1] = erase(1, a->root[1], b);
    a->holes--;
}

static block_t *new_block(long long start, long long size)
{
    static unsigned x = 2463534242u;
    block_t *b = zalloc(sizeof *b);
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    b->prio = x;
    b->start = start;
    b->size = size;
    return b;
}

/* id table */
static size_t home(const arena_t *a, int id)
{
    return (size_t)(((uint64_t)(uint32_t)id * 0x9E3779B97F4A7C15ull) >> 32) & (a->nslot - 1);
}

block_t *arena_find(const arena_t *a, int id)
{
    for (size_t i = home(a, id); a->slot[i]; i = (i + 1) & (a->nslot - 1))
        if (a->slot[i]->id == id)
            return a->slot[i];
    return NULL;
}

static void id_add(arena_t *a, block_t *b)
{
    size_t i = home(a, b->id);
    while (a->slot[i])
        i = (i + 1) & (a->nslot - 1);
    a->slot[i] = b;
}

static void id_del(arena_t *a, block_t *b)
{
    size_t i = home(a, b->id), mask = a->nslot - 1;
    while (a->slot[i] != b)
        i = (i + 1) & mask;
    a->slot[i] = NULL;
    for (i = (i + 1) & mask; a->slot[i]; i = (i + 1) & mask) {
        block_t *m = a->slot[i];
        a->slot[i] = NULL;
        id_add(a, m);
    }
}

tag_t *arena_tag(arena_t *a, const char *name)
{
    unsigned h = 2166136261u;
    for (const char *p = name; *p; p++)
        h = (h ^ (unsigned char)*p) * 16777619u;
    tag_t **head = &a->tags[h % TAG_BUCKETS];
    for (tag_t *t = *head; t; t = t->next)
        if (strcmp(t->name, name) == 0)
            return t;
    tag_t *t = zalloc(sizeof *t);
    strcpy(t->name, name);
    t->next = *head;
    *head = t;
    return t;
}

static void own(arena_t *a, block_t *b)
{
    tag_t *t = arena_tag(a, b->tag);
    b->tprev = NULL;
    b->tnext = t->head;
    if (t->head)
        t->head->tprev = b;
    t->head = b;
    t->count++;
    t->bytes += b->size;
    a->used += b->size;
    id_add(a, b);
}

static void disown(arena_t *a, block_t *b)
{
    tag_t *t = arena_tag(a, b->tag);
    if (b->tprev)
        b->tprev->tnext = b->tnext;
    else
        t->head = b->tnext;
    if (b->tnext)
        b->tnext->tprev = b->tprev;
    t->count--;
    t->bytes -= b->size;
    a->used -= b->size;
    id_del(a, b);
}

static void link_after(block_t *p, block_t *b)
{
    b->prev = p;
    b->next = p->next;
    if (p->next)
        p->next->prev = b;
    p->next = b;
}

static void drop(arena_t *a, block_t *b)
{
    detach(a, b);
    if (b->prev)
        b->prev->next = b->next;
    if (b->next)
        b->next->prev = b->prev;
    free(b);
}

void arena_init(arena_t *a, long long capacity)
{
    memset(a, 0, sizeof *a);
    a->capacity = capacity;
    a->nslot = 1 << 20;
    a->slot = zalloc(a->nslot * sizeof *a->slot);
    a->tags = zalloc(TAG_BUCKETS * sizeof *a->tags);
    attach(a, new_block(0, capacity));
}

void arena_release(arena_t *a)
{
    (void)a;
}

/* first block in tree order that can hold the request and is at least
 * min_size bytes long */
static block_t *first_in(int k, block_t *t, long long size, int c, long long min_size)
{
    if (!t || t->t[k].usable[c] < size)
        return NULL;
    if (k == 1 && t->size < min_size)
        return first_in(k, t->t[k].kid[1], size, c, min_size);
    block_t *f = first_in(k, t->t[k].kid[0], size, c, min_size);
    if (f)
        return f;
    if (!t->used && t->start + t->size - round_up(t->start, 1LL << c) >= size)
        return t;
    return first_in(k, t->t[k].kid[1], size, c, min_size);
}

static block_t *last_in(block_t *t, long long size, int c)
{
    if (!t || t->t[1].usable[c] < size)
        return NULL;
    block_t *f = last_in(t->t[1].kid[1], size, c);
    if (f)
        return f;
    if (t->start + t->size - round_up(t->start, 1LL << c) >= size)
        return t;
    return last_in(t->t[1].kid[0], size, c);
}

static block_t *choose(arena_t *a, long long size, long long align)
{
    int c = 0;
    while ((1LL << c) < align)
        c++;
    if (a->policy == FIRST_FIT)
        return first_in(0, a->root[0], size, c, 0);
    if (a->policy == BEST_FIT)
        return first_in(1, a->root[1], size, c, 0);
    block_t *big = last_in(a->root[1], size, c);
    return big ? first_in(1, a->root[1], size, c, big->size) : NULL;
}

block_t *arena_alloc(arena_t *a, int id, long long size, long long align, const char *tag)
{
    block_t *h = choose(a, size, align);
    if (!h)
        return NULL;
    long long at = round_up(h->start, align);
    long long front = at - h->start;
    long long back = h->start + h->size - (at + size);
    detach(a, h);
    if (front > 0) {
        block_t *b = new_block(at, size);
        link_after(h, b);
        h->size = front;
        attach(a, h);
        h = b;
    }
    h->start = at;
    h->size = size;
    h->used = 1;
    h->id = id;
    h->align = align;
    strcpy(h->tag, tag);
    attach(a, h);
    own(a, h);
    if (back > 0) {
        block_t *b = new_block(at + size, back);
        link_after(h, b);
        attach(a, b);
    }
    return h;
}

void arena_free(arena_t *a, block_t *b)
{
    disown(a, b);
    detach(a, b);
    b->used = 0;
    if (b->next && !b->next->used) {
        b->size += b->next->size;
        drop(a, b->next);
    }
    if (b->prev && !b->prev->used) {
        block_t *p = b->prev;
        detach(a, p);
        p->size += b->size;
        p->next = b->next;
        if (b->next)
            b->next->prev = p;
        free(b);
        b = p;
    }
    attach(a, b);
}

static void set_size(arena_t *a, block_t *b, long long size)
{
    tag_t *t = arena_tag(a, b->tag);
    t->bytes += size - b->size;
    a->used += size - b->size;
    b->size = size;
}

block_t *arena_resize(arena_t *a, block_t *b, long long size, int *moved)
{
    block_t *n = b->next && !b->next->used ? b->next : NULL;
    *moved = 0;
    if (size <= b->size) {
        long long spare = b->size - size;
        if (spare == 0)
            return b;
        set_size(a, b, size);
        if (n) {
            detach(a, n);
            n->start -= spare;
            n->size += spare;
        } else {
            n = new_block(b->start + size, spare);
            link_after(b, n);
        }
        attach(a, n);
        return b;
    }
    long long more = size - b->size;
    if (n && n->size >= more) {
        set_size(a, b, size);
        if (n->size == more) {
            drop(a, n);
        } else {
            detach(a, n);
            n->start += more;
            n->size -= more;
            attach(a, n);
        }
        return b;
    }
    if (!choose(a, size, b->align))
        return NULL;
    int id = b->id;
    long long align = b->align;
    char tag[TAG_MAX + 1];
    strcpy(tag, b->tag);
    /* the new block is carved while the old one is still in place, so for a
     * moment two blocks carry this id; arena_free removes the old one */
    block_t *fresh = arena_alloc(a, id, size, align, tag);
    arena_free(a, b);
    *moved = 1;
    return fresh;
}

static block_t *at_or_before(block_t *t, long long addr, block_t *best)
{
    while (t) {
        if (t->start <= addr) {
            if (!best || t->start > best->start)
                best = t;
            t = t->t[0].kid[1];
        } else {
            t = t->t[0].kid[0];
        }
    }
    return best;
}

block_t *arena_at(const arena_t *a, long long addr)
{
    if (addr < 0 || addr >= a->capacity)
        return NULL;
    return at_or_before(a->taken, addr, at_or_before(a->root[0], addr, NULL));
}
