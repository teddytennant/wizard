#include <stdlib.h>
#include "lisp.h"

int main(int argc, char **argv) {
    if (argc != 2) {
        fputs("usage: lisp file.lisp\n", stderr);
        return 2;
    }
    FILE *f = fopen(argv[1], "rb");
    if (!f) {
        perror(argv[1]);
        return 2;
    }
    static char src[1 << 20];
    size_t n = fread(src, 1, sizeof src - 1, f);
    fclose(f);
    src[n] = 0;

    gc_init();
    install_builtins();
    const char *p = src;
    Value form = NIL;
    gc_push(&form);
    while (!at_end(&p)) {
        form = read_form(&p);
        eval(form, global_env);
    }
    gc_pop(1);
    return 0;
}
