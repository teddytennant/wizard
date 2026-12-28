/* Turns source text into data. */
#include <ctype.h>
#include <stdlib.h>
#include <string.h>
#include "lisp.h"

static void skip(const char **src) {
    for (;;) {
        while (isspace((unsigned char)**src)) (*src)++;
        if (**src != ';') return;
        while (**src && **src != '\n') (*src)++;
    }
}

int at_end(const char **src) {
    skip(src);
    return !**src;
}

static Value read_string(const char **src) {
    char buf[1024];
    size_t n = 0;
    (*src)++;
    while (**src && **src != '"') {
        char c = *(*src)++;
        if (c == '\\' && **src) {
            c = *(*src)++;
            if (c == 'n') c = '\n';
        }
        if (n < sizeof buf) buf[n++] = c;
    }
    if (**src != '"') fail("unterminated string");
    (*src)++;
    return make_string(buf, n);
}

/* Lists are built front to back by linking each new pair behind the last. */
static Value read_list(const char **src) {
    Value head = NIL, tail = NIL, item = NIL;
    gc_push(&head);
    gc_push(&tail);
    gc_push(&item);
    for (;;) {
        skip(src);
        if (!**src) fail("unterminated list");
        if (**src == ')') break;
        if (**src == '.' && isspace((unsigned char)(*src)[1]) && tail != NIL) {
            (*src)++;
            item = read_form(src);
            tail->as.pair.cdr = item;
            gc_write(tail, item);
            skip(src);
            if (**src != ')') fail("bad dotted list");
            break;
        }
        item = read_form(src);
        Value cell = cons(item, NIL);
        if (tail == NIL) {
            head = cell;
        } else {
            tail->as.pair.cdr = cell;
            gc_write(tail, cell);
        }
        tail = cell;
    }
    (*src)++;
    gc_pop(3);
    return head;
}

Value read_form(const char **src) {
    skip(src);
    char c = **src;
    if (c == '(') {
        (*src)++;
        return read_list(src);
    }
    if (c == ')') fail("unexpected )");
    if (c == '\'') {
        (*src)++;
        Value q = NIL, sym = NIL;
        gc_push(&q);
        gc_push(&sym);
        q = read_form(src);
        q = cons(q, NIL);
        sym = intern("quote");
        q = cons(sym, q);
        gc_pop(2);
        return q;
    }
    if (c == '"') return read_string(src);
    char tok[128];
    size_t n = 0;
    while (**src && !isspace((unsigned char)**src) && !strchr("()'\";", **src)) {
        if (n == sizeof tok - 1) fail("token too long");
        tok[n++] = *(*src)++;
    }
    tok[n] = 0;
    if (!n) fail("unexpected end of input");
    char *end;
    long num = strtol(tok, &end, 10);
    if (!*end) return MKINT(num);
    if (!strcmp(tok, "#t")) return TRUE;
    if (!strcmp(tok, "#f")) return FALSE;
    return intern(tok);
}
