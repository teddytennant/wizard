/* The evaluator. Calls in tail position run in constant stack space. */
#include <stdlib.h>
#include <string.h>
#include "lisp.h"

#define MAX_ARGS 32

static Value car(Value v) {
    if (!IS(v, T_PAIR)) fail("bad syntax");
    return v->as.pair.car;
}

static Value cdr(Value v) {
    if (!IS(v, T_PAIR)) fail("bad syntax");
    return v->as.pair.cdr;
}

static Slot *lookup(Value env, Value sym, Value *owner) {
    for (; env != NIL; env = env->as.env.parent)
        for (size_t i = 0; i < env->as.env.len; i++)
            if (env->as.env.slots[i].key == sym) {
                if (owner) *owner = env;
                return &env->as.env.slots[i];
            }
    return NULL;
}

void env_define(Value env, Value sym, Value val) {
    for (size_t i = 0; i < env->as.env.len; i++)
        if (env->as.env.slots[i].key == sym) {
            env->as.env.slots[i].val = val;
            gc_write(env, val);
            return;
        }
    if (env->as.env.len == env->as.env.cap) {
        size_t cap = env->as.env.cap ? env->as.env.cap * 2 : 4;
        Slot *slots = realloc(env->as.env.slots, cap * sizeof *slots);
        if (!slots) fail("out of memory");
        env->as.env.slots = slots;
        env->as.env.cap = cap;
    }
    env->as.env.slots[env->as.env.len].key = sym;
    env->as.env.slots[env->as.env.len].val = val;
    env->as.env.len++;
    gc_write(env, sym);
    gc_write(env, val);
}

/* Binds a closure's parameters in a fresh frame. The caller keeps fn and args
 * rooted. */
static Value bind(Value fn, Value *args, int argc) {
    Value env = NIL, rest = NIL;
    gc_push(&env);
    gc_push(&rest);
    env = alloc(T_ENV);
    env->as.env.parent = fn->as.closure.env;
    gc_write(env, fn->as.closure.env);
    Value p = fn->as.closure.params;
    int i = 0;
    while (IS(p, T_PAIR)) {
        if (i == argc) fail("too few arguments");
        env_define(env, p->as.pair.car, args[i++]);
        p = p->as.pair.cdr;
    }
    if (IS(p, T_SYMBOL)) {
        for (int j = argc - 1; j >= i; j--) rest = cons(args[j], rest);
        env_define(env, p, rest);
    } else if (i != argc) {
        fail("too many arguments");
    }
    gc_pop(2);
    return env;
}

static Value make_closure(Value params, Value body, Value env) {
    gc_push(&params);
    gc_push(&body);
    gc_push(&env);
    Value v = alloc(T_CLOSURE);
    v->as.closure.params = params;
    v->as.closure.body = body;
    v->as.closure.env = env;
    gc_pop(3);
    return v;
}

static void check_builtin(Value fn, int argc) {
    if (argc < fn->as.builtin.min || (fn->as.builtin.max >= 0 && argc > fn->as.builtin.max))
        fail("%s: wrong number of arguments", fn->as.builtin.name);
}

/* Calls fn on argc values. The caller keeps the array rooted. */
Value apply(Value fn, Value *args, int argc) {
    if (IS(fn, T_BUILTIN)) {
        check_builtin(fn, argc);
        return fn->as.builtin.fn(args, argc);
    }
    if (!IS(fn, T_CLOSURE)) fail("not a function");
    Value env = NIL, body = NIL, result = NIL;
    gc_push(&fn);
    gc_push(&env);
    gc_push(&body);
    env = bind(fn, args, argc);
    for (body = fn->as.closure.body; body != NIL; body = cdr(body))
        result = eval(car(body), env);
    gc_pop(3);
    return result;
}

static int is_form(Value head, const char *name) {
    return IS(head, T_SYMBOL) && !strcmp(head->as.str.chars, name);
}

Value eval(Value expr, Value env) {
    static int depth;
    Value fn = NIL, args[MAX_ARGS], result = NIL, rest = NIL;
    gc_push(&expr);
    gc_push(&env);
    gc_push(&fn);
    gc_push(&rest);
    if (++depth > 6000) fail("recursion too deep");

tail:
    if (IS(expr, T_SYMBOL)) {
        Slot *s = lookup(env, expr, NULL);
        if (!s) fail("unbound variable: %s", expr->as.str.chars);
        result = s->val;
        goto done;
    }
    if (!IS(expr, T_PAIR)) {
        result = expr;
        goto done;
    }
    Value head = expr->as.pair.car;
    rest = expr->as.pair.cdr;

    if (is_form(head, "quote")) {
        result = car(rest);
        goto done;
    }
    if (is_form(head, "if")) {
        Value test = eval(car(rest), env);
        rest = cdr(rest);
        if (test != FALSE) {
            expr = car(rest);
        } else if (cdr(rest) != NIL) {
            expr = car(cdr(rest));
        } else {
            result = NIL;
            goto done;
        }
        goto tail;
    }
    if (is_form(head, "define")) {
        Value target = car(rest);
        if (IS(target, T_PAIR)) {
            fn = make_closure(cdr(target), cdr(rest), env);
            target = car(target);
        } else {
            fn = eval(car(cdr(rest)), env);
        }
        env_define(env, target, fn);
        result = NIL;
        goto done;
    }
    if (is_form(head, "set!")) {
        fn = eval(car(cdr(rest)), env);
        Value owner = NIL;
        Slot *s = lookup(env, car(rest), &owner);
        if (!s) fail("set!: unbound variable");
        s->val = fn;
        gc_write(owner, fn);
        result = NIL;
        goto done;
    }
    if (is_form(head, "lambda")) {
        result = make_closure(car(rest), cdr(rest), env);
        goto done;
    }
    if (is_form(head, "begin")) {
        goto body;
    }
    if (is_form(head, "let")) {
        /* (let ((name value) ...) body...) */
        fn = alloc(T_ENV);
        fn->as.env.parent = env;
        gc_write(fn, env);
        Value b;
        for (b = car(rest); b != NIL; b = cdr(b)) {
            Value val = eval(car(cdr(car(b))), env);
            env_define(fn, car(car(b)), val);
        }
        env = fn;
        rest = cdr(rest);
        goto body;
    }
    if (is_form(head, "while")) {
        while (eval(car(rest), env) != FALSE)
            for (fn = cdr(rest); fn != NIL; fn = cdr(fn)) eval(car(fn), env);
        result = NIL;
        goto done;
    }
    if (is_form(head, "and") || is_form(head, "or")) {
        int is_and = is_form(head, "and");
        if (rest == NIL) {
            result = is_and ? TRUE : FALSE;
            goto done;
        }
        for (; cdr(rest) != NIL; rest = cdr(rest)) {
            result = eval(car(rest), env);
            if ((result == FALSE) == is_and) goto done;
        }
        expr = car(rest);
        goto tail;
    }
    if (is_form(head, "cond")) {
        for (; rest != NIL; rest = cdr(rest)) {
            Value clause = car(rest);
            if (is_form(car(clause), "else") || eval(car(clause), env) != FALSE) {
                rest = cdr(clause);
                goto body;
            }
        }
        result = NIL;
        goto done;
    }

    {
        int argc = 0;
        fn = eval(head, env);
        for (; rest != NIL; rest = cdr(rest)) {
            if (argc == MAX_ARGS) fail("too many arguments");
            Value v = eval(car(rest), env);
            args[argc] = v;
            gc_push(&args[argc]);
            argc++;
        }
        if (IS(fn, T_BUILTIN)) {
            check_builtin(fn, argc);
            result = fn->as.builtin.fn(args, argc);
            gc_pop(argc);
            goto done;
        }
        if (!IS(fn, T_CLOSURE)) fail("not a function");
        env = bind(fn, args, argc);
        gc_pop(argc);
        rest = fn->as.closure.body;
    }

body:
    if (rest == NIL) {
        result = NIL;
        goto done;
    }
    for (; cdr(rest) != NIL; rest = cdr(rest)) eval(car(rest), env);
    expr = car(rest);
    goto tail;

done:
    depth--;
    gc_pop(4);
    return result;
}
