#include <assert.h>
#include <stdio.h>
#include "executor.h"

static int add(void *arg) { __sync_fetch_and_add((int *)arg, 1); return 0; }

int main(void) {
    int n = 0;
    pool *p = pool_new(4, 8);
    job *first = pool_submit(p, add, &n, 0, NULL, 0);
    for (int i = 0; i < 100; i++) {
        job *j = pool_submit(p, add, &n, i % 3, &first, 1);
        assert(j);
        job_release(j);
    }
    assert(job_wait(first) == JOB_DONE);
    job_release(first);
    pool_free(p);
    assert(n == 101);
    puts("ok");
    return 0;
}
