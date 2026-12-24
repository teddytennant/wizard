#ifndef LISP_H
#define LISP_H
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>

typedef struct Obj *Value;

typedef enum {
    T_PAIR, T_SYMBOL, T_STRING, T_VECTOR, T_CLOSURE, T_BUILTIN, T_ENV, T_TABLE, T_CONST
} Type;

typedef Value (*BuiltinFn)(Value *args, int argc);

typedef struct { Value key, val; } Slot;

struct Obj {
    struct Obj *next;      /* the young or the old list */
    struct Obj *gray;      /* collector work list */
    uint8_t type, old, mark, remembered;
    union {
        struct { Value car, cdr; } pair;
        struct { char *chars; size_t len; } str;       /* strings and symbols */
        struct { Value *items; size_t len; } vec;
        struct { Value params, body, env; } closure;
        struct { BuiltinFn fn; const char *name; int min, max; } builtin;
        struct { Value parent; Slot *slots; size_t len, cap; } env;
        struct { Slot *slots; size_t len, cap; } table; /* open addressing */
    } as;
};

/* Small integers live in the pointer itself. */
#define MKINT(n)   ((Value)(((uintptr_t)(intptr_t)(n) << 1) | 1))
#define ISINT(v)   (((uintptr_t)(v) & 1) != 0)
#define INTVAL(v)  ((intptr_t)(v) >> 1)
#define ISOBJ(v)   ((v) != NULL && !ISINT(v))
#define IS(v, t)   (ISOBJ(v) && (v)->type == (t))

/* NIL is the empty list, TRUE and FALSE the booleans. */
extern struct Obj nil_obj, true_obj, false_obj;
#define NIL    (&nil_obj)
#define TRUE   (&true_obj)
#define FALSE  (&false_obj)

/* gc.c */
void gc_init(void);
void gc_push(Value *slot);
void gc_pop(int n);
void gc_write(Value owner, Value child);
void gc_collect(int major);
Value alloc(Type type);
Value cons(Value car, Value cdr);
Value make_string(const char *chars, size_t len);
Value intern(const char *name);
Value make_vector(size_t len, Value fill);
extern Value global_env;

/* table.c */
int table_get(Value table, Value key, Value *out);
void table_put(Value table, Value key, Value val);
int table_del(Value table, Value key);
Value table_keys(Value table);

/* reader.c */
Value read_form(const char **src);
int at_end(const char **src);

/* print.c */
void print_value(FILE *out, Value v, int readable);

/* eval.c */
Value eval(Value expr, Value env);
Value apply(Value fn, Value *args, int argc);
void env_define(Value env, Value sym, Value val);

/* builtins.c */
void install_builtins(void);
int equal(Value a, Value b);
_Noreturn void fail(const char *fmt, ...);

#endif
