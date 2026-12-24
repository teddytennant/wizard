#define _GNU_SOURCE
#include <pthread.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <time.h>
#include "sync.h"

struct sy_mutex { pthread_mutex_t m; };
struct sy_cond { pthread_cond_t c; };
struct sy_thread { pthread_t t; void (*fn)(void *); void *arg; };

sy_mutex *sy_mutex_new(void) {
    sy_mutex *m = malloc(sizeof *m);
    pthread_mutex_init(&m->m, NULL);
    return m;
}
void sy_mutex_free(sy_mutex *m) { pthread_mutex_destroy(&m->m); free(m); }
void sy_lock(sy_mutex *m) { pthread_mutex_lock(&m->m); }
void sy_unlock(sy_mutex *m) { pthread_mutex_unlock(&m->m); }

sy_cond *sy_cond_new(void) {
    sy_cond *c = malloc(sizeof *c);
    pthread_condattr_t a;
    pthread_condattr_init(&a);
    pthread_condattr_setclock(&a, CLOCK_MONOTONIC);
    pthread_cond_init(&c->c, &a);
    pthread_condattr_destroy(&a);
    return c;
}
void sy_cond_free(sy_cond *c) { pthread_cond_destroy(&c->c); free(c); }
void sy_wait(sy_cond *c, sy_mutex *m) { pthread_cond_wait(&c->c, &m->m); }
int sy_wait_until(sy_cond *c, sy_mutex *m, uint64_t deadline_ms) {
    struct timespec ts = {deadline_ms / 1000, (deadline_ms % 1000) * 1000000L};
    if (sy_now_ms() >= deadline_ms) return 1;
    pthread_cond_timedwait(&c->c, &m->m, &ts);
    return sy_now_ms() >= deadline_ms;
}
void sy_signal(sy_cond *c) { pthread_cond_signal(&c->c); }
void sy_broadcast(sy_cond *c) { pthread_cond_broadcast(&c->c); }

static void *trampoline(void *p) { sy_thread *t = p; t->fn(t->arg); return NULL; }
sy_thread *sy_thread_start(void (*fn)(void *), void *arg) {
    sy_thread *t = malloc(sizeof *t);
    t->fn = fn;
    t->arg = arg;
    pthread_create(&t->t, NULL, trampoline, t);
    return t;
}
void sy_thread_join(sy_thread *t) { pthread_join(t->t, NULL); free(t); }

int sy_self(void) {
    static atomic_int next = 1;
    static _Thread_local int id;
    if (!id) id = atomic_fetch_add(&next, 1);
    return id;
}
uint64_t sy_now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}
