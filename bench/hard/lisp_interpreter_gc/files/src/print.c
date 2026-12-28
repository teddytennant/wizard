#include "lisp.h"

void print_value(FILE *out, Value v, int readable) {
    if (ISINT(v)) { fprintf(out, "%ld", (long)INTVAL(v)); return; }
    if (v == NIL) { fputs("()", out); return; }
    if (v == TRUE) { fputs("#t", out); return; }
    if (v == FALSE) { fputs("#f", out); return; }
    switch ((Type)v->type) {
    case T_SYMBOL: fputs(v->as.str.chars, out); break;
    case T_STRING:
        if (readable) fprintf(out, "\"%s\"", v->as.str.chars);
        else fputs(v->as.str.chars, out);
        break;
    case T_PAIR:
        fputc('(', out);
        for (;;) {
            print_value(out, v->as.pair.car, readable);
            v = v->as.pair.cdr;
            if (!IS(v, T_PAIR)) break;
            fputc(' ', out);
        }
        if (v != NIL) {
            fputs(" . ", out);
            print_value(out, v, readable);
        }
        fputc(')', out);
        break;
    case T_VECTOR:
        fputs("#(", out);
        for (size_t i = 0; i < v->as.vec.len; i++) {
            if (i) fputc(' ', out);
            print_value(out, v->as.vec.items[i], readable);
        }
        fputc(')', out);
        break;
    case T_CLOSURE: fputs("#<lambda>", out); break;
    case T_BUILTIN: fprintf(out, "#<builtin %s>", v->as.builtin.name); break;
    case T_ENV: fputs("#<env>", out); break;
    case T_TABLE: fputs("#<table>", out); break;
    case T_CONST: break;
    }
}
