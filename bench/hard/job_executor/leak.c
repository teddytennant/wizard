/* Count live allocations made by the objects under test (linked with -Wl,--wrap). */
#include <stdlib.h>
long live_allocs;
void *__real_malloc(size_t);
void *__real_calloc(size_t, size_t);
void *__real_realloc(void *, size_t);
void *__real_aligned_alloc(size_t, size_t);
void __real_free(void *);
void *__wrap_malloc(size_t n) { void *p = __real_malloc(n); live_allocs += p != NULL; return p; }
void *__wrap_calloc(size_t n, size_t k) { void *p = __real_calloc(n, k); live_allocs += p != NULL; return p; }
void *__wrap_aligned_alloc(size_t a, size_t n) { void *p = __real_aligned_alloc(a, n); live_allocs += p != NULL; return p; }
void *__wrap_realloc(void *q, size_t n) {
    void *p = __real_realloc(q, n);
    if (!q) live_allocs += p != NULL;
    else if (!n && !p) live_allocs--;
    return p;
}
void __wrap_free(void *p) { live_allocs -= p != NULL; __real_free(p); }
