/* A generational mark and sweep collector. Objects never move.
 *
 * New objects are young. A minor collection marks young objects reachable from
 * the roots and from remembered old objects, frees the rest and promotes the
 * survivors. A major collection marks and sweeps everything.
 *
 * LISP_NURSERY sets how many objects are allocated between minor collections and
 * LISP_HEAP how many old objects trigger the first major one. */
#include <stdlib.h>
#include <string.h>
#include "lisp.h"

struct Obj nil_obj = { .type = T_CONST }, true_obj = { .type = T_CONST }, false_obj = { .type = T_CONST };
Value global_env;

static struct Obj *young, *old_list;
static size_t nyoung, nold;
static size_t nursery = 4096, heap_limit = 65536, heap_floor = 65536;

static Value **roots;
static size_t nroots, caproots;

static Value *remembered;
static size_t nrem, caprem;

static Value *symbols;
static size_t nsym, capsym;

static struct Obj *grays;

static void *grow(void *p, size_t *cap, size_t size) {
    *cap = *cap ? *cap * 2 : 64;
    p = realloc(p, *cap * size);
    if (!p) fail("out of memory");
    return p;
}

void gc_push(Value *slot) {
    if (nroots == caproots) roots = grow(roots, &caproots, sizeof *roots);
    roots[nroots++] = slot;
}

void gc_pop(int n) { nroots -= (size_t)n; }

void gc_write(Value owner, Value child) {
    if (!ISOBJ(owner) || !ISOBJ(child)) return;
    if (!owner->old || child->old || owner->remembered) return;
    if (nrem == caprem) remembered = grow(remembered, &caprem, sizeof *remembered);
    owner->remembered = 1;
    remembered[nrem++] = owner;
}

static int constant(Value v) { return v == NIL || v == TRUE || v == FALSE; }

static void shade(Value v, int major) {
    if (!ISOBJ(v) || constant(v) || v->mark) return;
    if (!major && v->old) return;
    v->mark = 1;
    v->gray = grays;
    grays = v;
}

static void scan(Value v, int major) {
    switch ((Type)v->type) {
    case T_PAIR:
        shade(v->as.pair.car, major);
        shade(v->as.pair.cdr, major);
        break;
    case T_VECTOR:
        for (size_t i = 0; i < v->as.vec.len; i++) shade(v->as.vec.items[i], major);
        break;
    case T_CLOSURE:
        shade(v->as.closure.params, major);
        shade(v->as.closure.body, major);
        shade(v->as.closure.env, major);
        break;
    case T_ENV:
        shade(v->as.env.parent, major);
        for (size_t i = 0; i < v->as.env.len; i++) {
            shade(v->as.env.slots[i].key, major);
            shade(v->as.env.slots[i].val, major);
        }
        break;
    case T_TABLE:
        for (size_t i = 0; i < v->as.table.cap; i++) {
            shade(v->as.table.slots[i].key, major);
            shade(v->as.table.slots[i].val, major);
        }
        break;
    case T_SYMBOL:
    case T_STRING:
    case T_BUILTIN:
    case T_CONST:
        break;
    }
}

static void release(Value v) {
    switch ((Type)v->type) {
    case T_STRING:
    case T_SYMBOL: free(v->as.str.chars); break;
    case T_VECTOR: free(v->as.vec.items); break;
    case T_ENV: free(v->as.env.slots); break;
    case T_TABLE: free(v->as.table.slots); break;
    default: break;
    }
    free(v);
}

/* The symbol table does not keep symbols alive. Forget the ones about to die. */
static void prune_symbols(int major) {
    size_t n = 0;
    for (size_t i = 0; i < nsym; i++) {
        Value s = symbols[i];
        if (s->mark || (!major && s->old)) symbols[n++] = s;
    }
    nsym = n;
}

void gc_collect(int major) {
    shade(global_env, major);
    for (size_t i = 0; i < nroots; i++) shade(*roots[i], major);
    if (!major)
        for (size_t i = 0; i < nrem; i++) scan(remembered[i], major);
    while (grays) {
        Value v = grays;
        grays = v->gray;
        scan(v, major);
    }
    prune_symbols(major);
    for (size_t i = 0; i < nrem; i++) remembered[i]->remembered = 0;
    nrem = 0;

    if (major) {
        struct Obj **p = &old_list;
        while (*p) {
            Value v = *p;
            if (v->mark) {
                v->mark = 0;
                p = &v->next;
            } else {
                *p = v->next;
                release(v);
                nold--;
            }
        }
    }
    /* Every survivor of the nursery is promoted. */
    while (young) {
        Value v = young;
        young = v->next;
        if (v->mark) {
            v->mark = 0;
            v->old = 1;
            v->next = old_list;
            old_list = v;
            nold++;
        } else {
            release(v);
        }
    }
    nyoung = 0;
}

Value alloc(Type type) {
    if (nyoung >= nursery) {
        int major = nold >= heap_limit;
        gc_collect(major);
        if (major) heap_limit = nold * 2 > heap_floor ? nold * 2 : heap_floor;
    }
    Value v = calloc(1, sizeof *v);
    if (!v) fail("out of memory");
    v->type = (uint8_t)type;
    v->next = young;
    young = v;
    nyoung++;
    return v;
}

Value cons(Value car, Value cdr) {
    gc_push(&car);
    gc_push(&cdr);
    Value v = alloc(T_PAIR);
    v->as.pair.car = car;
    v->as.pair.cdr = cdr;
    gc_pop(2);
    return v;
}

/* chars may point into a string object, which the caller keeps rooted. */
Value make_string(const char *chars, size_t len) {
    char *copy = malloc(len + 1);
    if (!copy) fail("out of memory");
    memcpy(copy, chars, len);
    copy[len] = 0;
    Value v = alloc(T_STRING);
    v->as.str.chars = copy;
    v->as.str.len = len;
    return v;
}

Value intern(const char *name) {
    for (size_t i = 0; i < nsym; i++)
        if (strcmp(symbols[i]->as.str.chars, name) == 0) return symbols[i];
    char *copy = strdup(name);
    if (!copy) fail("out of memory");
    Value v = alloc(T_SYMBOL);
    v->as.str.chars = copy;
    v->as.str.len = strlen(copy);
    if (nsym == capsym) symbols = grow(symbols, &capsym, sizeof *symbols);
    symbols[nsym++] = v;
    return v;
}

Value make_vector(size_t len, Value fill) {
    gc_push(&fill);
    Value *items = malloc((len ? len : 1) * sizeof *items);
    if (!items) fail("out of memory");
    for (size_t i = 0; i < len; i++) items[i] = fill;
    Value v = alloc(T_VECTOR);
    v->as.vec.items = items;
    v->as.vec.len = len;
    gc_pop(1);
    return v;
}

static size_t env_size(const char *name, size_t fallback) {
    const char *s = getenv(name);
    long n = s ? atol(s) : 0;
    return n > 0 ? (size_t)n : fallback;
}

void gc_init(void) {
    nursery = env_size("LISP_NURSERY", nursery);
    heap_floor = heap_limit = env_size("LISP_HEAP", heap_limit);
    global_env = alloc(T_ENV);
    global_env->as.env.parent = NIL;
}
