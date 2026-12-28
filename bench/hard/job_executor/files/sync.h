/* Threading primitives used by the executor. sync.c implements them with pthreads.
 * Do not change this file. Test builds link a different implementation. */
#ifndef SYNC_H
#define SYNC_H
#include <stdint.h>

typedef struct sy_mutex sy_mutex;
typedef struct sy_cond sy_cond;
typedef struct sy_thread sy_thread;

sy_mutex *sy_mutex_new(void);
void sy_mutex_free(sy_mutex *m);   /* must be unlocked and unused */
void sy_lock(sy_mutex *m);         /* not recursive */
void sy_unlock(sy_mutex *m);       /* only by the owner */

sy_cond *sy_cond_new(void);
void sy_cond_free(sy_cond *c);     /* must have no waiters */
void sy_wait(sy_cond *c, sy_mutex *m);  /* may wake spuriously */
/* Returns 0 if woken (possibly spuriously), 1 once sy_now_ms() >= deadline_ms. */
int sy_wait_until(sy_cond *c, sy_mutex *m, uint64_t deadline_ms);
void sy_signal(sy_cond *c);        /* wakes any one waiter */
void sy_broadcast(sy_cond *c);

sy_thread *sy_thread_start(void (*fn)(void *), void *arg);
void sy_thread_join(sy_thread *t); /* exactly once per thread; frees t */

/* A small positive number that is unique to the calling thread. */
int sy_self(void);

uint64_t sy_now_ms(void);          /* monotonic */
#endif
