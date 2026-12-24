/* Hash tables keyed by symbols, strings and integers, with linear probing. A
 * NULL key is a free slot. */
#include <stdlib.h>
#include <string.h>
#include "lisp.h"

static size_t hash(Value key) {
    if (ISINT(key)) return (size_t)INTVAL(key) * 2654435761u;
    size_t h = 1469598103u;
    for (size_t i = 0; i < key->as.str.len; i++)
        h = (h ^ (unsigned char)key->as.str.chars[i]) * 16777619u;
    return h;
}

static int same_key(Value a, Value b) {
    if (a == b) return 1;
    return IS(a, T_STRING) && IS(b, T_STRING) && equal(a, b);
}

static size_t find(const Slot *slots, size_t cap, Value key) {
    size_t i = hash(key) & (cap - 1);
    while (slots[i].key && !same_key(slots[i].key, key)) i = (i + 1) & (cap - 1);
    return i;
}

static void check_key(Value key) {
    if (!ISINT(key) && !IS(key, T_STRING) && !IS(key, T_SYMBOL))
        fail("table keys are integers, strings and symbols");
}

int table_get(Value t, Value key, Value *out) {
    check_key(key);
    if (!t->as.table.cap) return 0;
    size_t i = find(t->as.table.slots, t->as.table.cap, key);
    if (!t->as.table.slots[i].key) return 0;
    *out = t->as.table.slots[i].val;
    return 1;
}

static void resize(Value t) {
    size_t cap = t->as.table.cap ? t->as.table.cap * 2 : 8;
    Slot *slots = calloc(cap, sizeof *slots);
    if (!slots) fail("out of memory");
    for (size_t i = 0; i < t->as.table.cap; i++) {
        Slot s = t->as.table.slots[i];
        if (s.key) slots[find(slots, cap, s.key)] = s;
    }
    free(t->as.table.slots);
    t->as.table.slots = slots;
    t->as.table.cap = cap;
}

void table_put(Value t, Value key, Value val) {
    check_key(key);
    if ((t->as.table.len + 1) * 4 > t->as.table.cap * 3) resize(t);
    size_t i = find(t->as.table.slots, t->as.table.cap, key);
    if (!t->as.table.slots[i].key) {
        t->as.table.slots[i].key = key;
        t->as.table.len++;
        gc_write(t, key);
        gc_write(t, val);
    }
    t->as.table.slots[i].val = val;
}

int table_del(Value t, Value key) {
    check_key(key);
    size_t cap = t->as.table.cap;
    if (!cap) return 0;
    Slot *slots = t->as.table.slots;
    size_t i = find(slots, cap, key);
    if (!slots[i].key) return 0;
    slots[i].key = slots[i].val = NULL;
    t->as.table.len--;
    /* Put back the entries of the run that follows the hole. */
    for (size_t j = (i + 1) & (cap - 1); slots[j].key; j = (j + 1) & (cap - 1)) {
        Slot s = slots[j];
        slots[j].key = slots[j].val = NULL;
        slots[find(slots, cap, s.key)] = s;
    }
    return 1;
}

Value table_keys(Value t) {
    Value out = NIL;
    gc_push(&t);
    gc_push(&out);
    for (size_t i = 0; i < t->as.table.cap; i++)
        if (t->as.table.slots[i].key) out = cons(t->as.table.slots[i].key, out);
    gc_pop(2);
    return out;
}
