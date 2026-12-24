#include <stdarg.h>
#include <stdlib.h>
#include <string.h>
#include "lisp.h"

_Noreturn void fail(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    fflush(stdout);
    fputs("error: ", stderr);
    vfprintf(stderr, fmt, ap);
    fputc('\n', stderr);
    va_end(ap);
    exit(1);
}

static intptr_t num(Value v) {
    if (!ISINT(v)) fail("not a number");
    return INTVAL(v);
}

static Value need(Value v, Type t) {
    if (!IS(v, t)) fail("wrong type of argument");
    return v;
}

static Value boolean(int b) { return b ? TRUE : FALSE; }

/* A list under construction. head and tail must be rooted by the owner. */
typedef struct { Value head, tail; } List;

static void list_start(List *l) {
    l->head = l->tail = NIL;
    gc_push(&l->head);
    gc_push(&l->tail);
}

static void list_add(List *l, Value item) {
    Value cell = cons(item, NIL);
    if (l->tail == NIL) {
        l->head = cell;
    } else {
        l->tail->as.pair.cdr = cell;
        gc_write(l->tail, cell);
    }
    l->tail = cell;
}

static Value list_finish(List *l) {
    gc_pop(2);
    return l->head;
}

static Value b_add(Value *a, int n) {
    intptr_t s = 0;
    for (int i = 0; i < n; i++) s += num(a[i]);
    return MKINT(s);
}
static Value b_sub(Value *a, int n) {
    intptr_t s = num(a[0]);
    if (n == 1) return MKINT(-s);
    for (int i = 1; i < n; i++) s -= num(a[i]);
    return MKINT(s);
}
static Value b_mul(Value *a, int n) {
    intptr_t s = 1;
    for (int i = 0; i < n; i++) s *= num(a[i]);
    return MKINT(s);
}
static Value b_div(Value *a, int n) {
    (void)n;
    if (!num(a[1])) fail("division by zero");
    return MKINT(num(a[0]) / num(a[1]));
}
static Value b_mod(Value *a, int n) {
    (void)n;
    if (!num(a[1])) fail("division by zero");
    return MKINT(num(a[0]) % num(a[1]));
}
static Value b_numeq(Value *a, int n) { (void)n; return boolean(num(a[0]) == num(a[1])); }
static Value b_lt(Value *a, int n) { (void)n; return boolean(num(a[0]) < num(a[1])); }
static Value b_gt(Value *a, int n) { (void)n; return boolean(num(a[0]) > num(a[1])); }
static Value b_le(Value *a, int n) { (void)n; return boolean(num(a[0]) <= num(a[1])); }
static Value b_ge(Value *a, int n) { (void)n; return boolean(num(a[0]) >= num(a[1])); }

static Value b_cons(Value *a, int n) { (void)n; return cons(a[0], a[1]); }
static Value b_car(Value *a, int n) { (void)n; return need(a[0], T_PAIR)->as.pair.car; }
static Value b_cdr(Value *a, int n) { (void)n; return need(a[0], T_PAIR)->as.pair.cdr; }
static Value b_set_car(Value *a, int n) {
    (void)n;
    need(a[0], T_PAIR)->as.pair.car = a[1];
    gc_write(a[0], a[1]);
    return NIL;
}
static Value b_set_cdr(Value *a, int n) {
    (void)n;
    need(a[0], T_PAIR)->as.pair.cdr = a[1];
    gc_write(a[0], a[1]);
    return NIL;
}
static Value b_list(Value *a, int n) {
    Value out = NIL;
    gc_push(&out);
    for (int i = n - 1; i >= 0; i--) out = cons(a[i], out);
    gc_pop(1);
    return out;
}
static Value b_length(Value *a, int n) {
    (void)n;
    intptr_t len = 0;
    for (Value p = a[0]; p != NIL; p = need(p, T_PAIR)->as.pair.cdr) len++;
    return MKINT(len);
}
static Value b_reverse(Value *a, int n) {
    (void)n;
    Value out = NIL;
    gc_push(&out);
    for (Value p = a[0]; p != NIL; p = p->as.pair.cdr) out = cons(need(p, T_PAIR)->as.pair.car, out);
    gc_pop(1);
    return out;
}
static Value b_append(Value *a, int n) {
    (void)n;
    List l;
    list_start(&l);
    for (Value p = a[0]; p != NIL; p = p->as.pair.cdr) list_add(&l, need(p, T_PAIR)->as.pair.car);
    if (l.tail == NIL) {
        l.head = a[1];
    } else {
        l.tail->as.pair.cdr = a[1];
        gc_write(l.tail, a[1]);
    }
    return list_finish(&l);
}
static Value b_map(Value *a, int n) {
    (void)n;
    List l;
    Value p = a[1], item = NIL;
    gc_push(&p);
    gc_push(&item);
    list_start(&l);
    for (; p != NIL; p = p->as.pair.cdr) {
        item = need(p, T_PAIR)->as.pair.car;
        item = apply(a[0], &item, 1);
        list_add(&l, item);
    }
    Value out = list_finish(&l);
    gc_pop(2);
    return out;
}
static Value b_filter(Value *a, int n) {
    (void)n;
    List l;
    Value p = a[1], item = NIL;
    gc_push(&p);
    gc_push(&item);
    list_start(&l);
    for (; p != NIL; p = p->as.pair.cdr) {
        item = need(p, T_PAIR)->as.pair.car;
        Value arg = item;
        if (apply(a[0], &arg, 1) != FALSE) list_add(&l, item);
    }
    Value out = list_finish(&l);
    gc_pop(2);
    return out;
}
static Value b_fold(Value *a, int n) {
    (void)n;
    Value args[2] = { a[1], NIL }, p = a[2];
    gc_push(&args[0]);
    gc_push(&args[1]);
    gc_push(&p);
    for (; p != NIL; p = p->as.pair.cdr) {
        args[1] = need(p, T_PAIR)->as.pair.car;
        args[0] = apply(a[0], args, 2);
    }
    gc_pop(3);
    return args[0];
}
static Value b_apply(Value *a, int n) {
    (void)n;
    Value args[32];
    int argc = 0;
    /* The list is rooted by a[1], and so is everything in it. */
    for (Value p = a[1]; p != NIL; p = p->as.pair.cdr) {
        if (argc == 32) fail("apply: too many arguments");
        args[argc] = need(p, T_PAIR)->as.pair.car;
        gc_push(&args[argc]);
        argc++;
    }
    Value out = apply(a[0], args, argc);
    gc_pop(argc);
    return out;
}

/* Merge sort that relinks the pairs of a fresh copy of the list. */
static Value merge(Value less, Value x, Value y) {
    Value head = NIL, tail = NIL, pick = NIL, args[2] = { NIL, NIL };
    gc_push(&less);
    gc_push(&x);
    gc_push(&y);
    gc_push(&head);
    gc_push(&tail);
    gc_push(&pick);
    gc_push(&args[0]);
    gc_push(&args[1]);
    while (x != NIL || y != NIL) {
        int from_y = x == NIL;
        if (x != NIL && y != NIL) {
            args[0] = y->as.pair.car;
            args[1] = x->as.pair.car;
            from_y = apply(less, args, 2) != FALSE;
        }
        if (from_y) {
            pick = y;
            y = y->as.pair.cdr;
        } else {
            pick = x;
            x = x->as.pair.cdr;
        }
        if (tail == NIL) {
            head = pick;
        } else {
            tail->as.pair.cdr = pick;
            gc_write(tail, pick);
        }
        tail = pick;
    }
    gc_pop(8);
    return head;
}

static Value sort_list(Value less, Value list) {
    if (list == NIL || list->as.pair.cdr == NIL) return list;
    Value slow = list, fast = list->as.pair.cdr, second = NIL;
    while (fast != NIL && fast->as.pair.cdr != NIL) {
        slow = slow->as.pair.cdr;
        fast = fast->as.pair.cdr->as.pair.cdr;
    }
    second = slow->as.pair.cdr;
    slow->as.pair.cdr = NIL;
    gc_push(&less);
    gc_push(&list);
    gc_push(&second);
    list = sort_list(less, list);
    second = sort_list(less, second);
    Value out = merge(less, list, second);
    gc_pop(3);
    return out;
}

/* (sort less? list), stable */
static Value b_sort(Value *a, int n) {
    (void)n;
    List l;
    list_start(&l);
    for (Value p = a[1]; p != NIL; p = p->as.pair.cdr) list_add(&l, need(p, T_PAIR)->as.pair.car);
    Value copy = list_finish(&l);
    return sort_list(a[0], copy);
}

static Value b_vector(Value *a, int n) {
    Value v = make_vector((size_t)n, NIL);
    for (int i = 0; i < n; i++) {
        v->as.vec.items[i] = a[i];
        gc_write(v, a[i]);
    }
    return v;
}
static Value b_make_vector(Value *a, int n) {
    intptr_t len = num(a[0]);
    if (len < 0) fail("make-vector: negative length");
    return make_vector((size_t)len, n > 1 ? a[1] : NIL);
}
static size_t vindex(Value v, Value i) {
    need(v, T_VECTOR);
    intptr_t k = num(i);
    if (k < 0 || (size_t)k >= v->as.vec.len) fail("vector index out of range");
    return (size_t)k;
}
static Value b_vector_ref(Value *a, int n) { (void)n; size_t i = vindex(a[0], a[1]); return a[0]->as.vec.items[i]; }
static Value b_vector_set(Value *a, int n) {
    (void)n;
    size_t i = vindex(a[0], a[1]);
    a[0]->as.vec.items[i] = a[2];
    gc_write(a[0], a[2]);
    return NIL;
}
static Value b_vector_length(Value *a, int n) { (void)n; return MKINT(need(a[0], T_VECTOR)->as.vec.len); }
static Value b_vector_fill(Value *a, int n) {
    (void)n;
    Value v = need(a[0], T_VECTOR);
    for (size_t i = 0; i < v->as.vec.len; i++) v->as.vec.items[i] = a[1];
    gc_write(v, a[1]);
    return NIL;
}
static Value b_vector_to_list(Value *a, int n) {
    (void)n;
    Value v = need(a[0], T_VECTOR), out = NIL;
    gc_push(&out);
    for (size_t i = v->as.vec.len; i-- > 0;) out = cons(v->as.vec.items[i], out);
    gc_pop(1);
    return out;
}
static Value b_list_to_vector(Value *a, int n) {
    (void)n;
    size_t len = 0;
    for (Value p = a[0]; p != NIL; p = need(p, T_PAIR)->as.pair.cdr) len++;
    Value v = make_vector(len, NIL);
    size_t i = 0;
    for (Value p = a[0]; p != NIL; p = p->as.pair.cdr) {
        v->as.vec.items[i++] = p->as.pair.car;
        gc_write(v, p->as.pair.car);
    }
    return v;
}
static Value b_vector_map(Value *a, int n) {
    (void)n;
    Value src = need(a[1], T_VECTOR), out = NIL, item = NIL;
    gc_push(&out);
    gc_push(&item);
    out = make_vector(src->as.vec.len, NIL);
    for (size_t i = 0; i < src->as.vec.len; i++) {
        item = src->as.vec.items[i];
        item = apply(a[0], &item, 1);
        out->as.vec.items[i] = item;
        gc_write(out, item);
    }
    gc_pop(2);
    return out;
}

static Value b_eq(Value *a, int n) { (void)n; return boolean(a[0] == a[1]); }

int equal(Value a, Value b) {
    for (;;) {
        if (a == b) return 1;
        if (!ISOBJ(a) || !ISOBJ(b) || a->type != b->type) return 0;
        if (a->type == T_STRING)
            return a->as.str.len == b->as.str.len && !memcmp(a->as.str.chars, b->as.str.chars, a->as.str.len);
        if (a->type == T_VECTOR) {
            if (a->as.vec.len != b->as.vec.len) return 0;
            for (size_t i = 0; i < a->as.vec.len; i++)
                if (!equal(a->as.vec.items[i], b->as.vec.items[i])) return 0;
            return 1;
        }
        if (a->type != T_PAIR || !equal(a->as.pair.car, b->as.pair.car)) return 0;
        a = a->as.pair.cdr;
        b = b->as.pair.cdr;
    }
}
static Value b_equal(Value *a, int n) { (void)n; return boolean(equal(a[0], a[1])); }
static Value b_nullp(Value *a, int n) { (void)n; return boolean(a[0] == NIL); }
static Value b_pairp(Value *a, int n) { (void)n; return boolean(IS(a[0], T_PAIR)); }
static Value b_symbolp(Value *a, int n) { (void)n; return boolean(IS(a[0], T_SYMBOL)); }
static Value b_not(Value *a, int n) { (void)n; return boolean(a[0] == FALSE); }

static Value b_string_append(Value *a, int n) {
    size_t len = 0;
    for (int i = 0; i < n; i++) len += need(a[i], T_STRING)->as.str.len;
    char *buf = malloc(len + 1);
    if (!buf) fail("out of memory");
    size_t at = 0;
    for (int i = 0; i < n; i++) {
        memcpy(buf + at, a[i]->as.str.chars, a[i]->as.str.len);
        at += a[i]->as.str.len;
    }
    Value out = make_string(buf, len);
    free(buf);
    return out;
}
static Value b_string_to_symbol(Value *a, int n) { (void)n; return intern(need(a[0], T_STRING)->as.str.chars); }
static Value b_symbol_to_string(Value *a, int n) {
    (void)n;
    need(a[0], T_SYMBOL);
    return make_string(a[0]->as.str.chars, a[0]->as.str.len);
}
static Value b_number_to_string(Value *a, int n) {
    (void)n;
    char buf[32];
    int len = snprintf(buf, sizeof buf, "%ld", (long)num(a[0]));
    return make_string(buf, (size_t)len);
}

static Value b_make_table(Value *a, int n) { (void)a; (void)n; return alloc(T_TABLE); }
static Value b_table_ref(Value *a, int n) {
    Value out;
    if (table_get(need(a[0], T_TABLE), a[1], &out)) return out;
    return n > 2 ? a[2] : FALSE;
}
static Value b_table_set(Value *a, int n) { (void)n; table_put(need(a[0], T_TABLE), a[1], a[2]); return NIL; }
static Value b_table_del(Value *a, int n) { (void)n; return boolean(table_del(need(a[0], T_TABLE), a[1])); }
static Value b_table_keys(Value *a, int n) { (void)n; return table_keys(need(a[0], T_TABLE)); }

static Value b_print(Value *a, int n) {
    for (int i = 0; i < n; i++) {
        if (i) putchar(' ');
        print_value(stdout, a[i], 0);
    }
    putchar('\n');
    return NIL;
}
static Value b_write(Value *a, int n) {
    (void)n;
    print_value(stdout, a[0], 1);
    putchar('\n');
    return NIL;
}
static Value b_gc(Value *a, int n) { (void)a; (void)n; gc_collect(1); return NIL; }

void install_builtins(void) {
    static const struct { const char *name; BuiltinFn fn; int min, max; } all[] = {
        {"+", b_add, 0, -1}, {"-", b_sub, 1, -1}, {"*", b_mul, 0, -1}, {"/", b_div, 2, 2},
        {"mod", b_mod, 2, 2}, {"=", b_numeq, 2, 2}, {"<", b_lt, 2, 2}, {">", b_gt, 2, 2},
        {"<=", b_le, 2, 2}, {">=", b_ge, 2, 2}, {"cons", b_cons, 2, 2}, {"car", b_car, 1, 1},
        {"cdr", b_cdr, 1, 1}, {"set-car!", b_set_car, 2, 2}, {"set-cdr!", b_set_cdr, 2, 2},
        {"list", b_list, 0, -1}, {"length", b_length, 1, 1}, {"reverse", b_reverse, 1, 1},
        {"append", b_append, 2, 2}, {"map", b_map, 2, 2}, {"filter", b_filter, 2, 2},
        {"fold", b_fold, 3, 3}, {"apply", b_apply, 2, 2}, {"sort", b_sort, 2, 2},
        {"vector", b_vector, 0, -1}, {"make-vector", b_make_vector, 1, 2},
        {"vector-ref", b_vector_ref, 2, 2}, {"vector-set!", b_vector_set, 3, 3},
        {"vector-length", b_vector_length, 1, 1}, {"vector-fill!", b_vector_fill, 2, 2},
        {"vector->list", b_vector_to_list, 1, 1}, {"list->vector", b_list_to_vector, 1, 1},
        {"vector-map", b_vector_map, 2, 2}, {"eq?", b_eq, 2, 2}, {"equal?", b_equal, 2, 2},
        {"null?", b_nullp, 1, 1}, {"pair?", b_pairp, 1, 1}, {"symbol?", b_symbolp, 1, 1},
        {"not", b_not, 1, 1}, {"string-append", b_string_append, 0, -1},
        {"string->symbol", b_string_to_symbol, 1, 1}, {"symbol->string", b_symbol_to_string, 1, 1},
        {"number->string", b_number_to_string, 1, 1}, {"make-table", b_make_table, 0, 0},
        {"table-ref", b_table_ref, 2, 3}, {"table-set!", b_table_set, 3, 3},
        {"table-delete!", b_table_del, 2, 2}, {"table-keys", b_table_keys, 1, 1},
        {"print", b_print, 0, -1}, {"write", b_write, 1, 1}, {"gc", b_gc, 0, 0},
    };
    for (size_t i = 0; i < sizeof all / sizeof *all; i++) {
        Value sym = NIL, fn = NIL;
        gc_push(&sym);
        gc_push(&fn);
        sym = intern(all[i].name);
        fn = alloc(T_BUILTIN);
        fn->as.builtin.fn = all[i].fn;
        fn->as.builtin.name = all[i].name;
        fn->as.builtin.min = all[i].min;
        fn->as.builtin.max = all[i].max;
        env_define(global_env, sym, fn);
        gc_pop(2);
    }
}
