#include <stdlib.h>
#include <string.h>
#include "executor.h"
#include "sync.h"

struct job {
    pool *owner;
    job_fn fn;
    void *arg;
    int prio;
    int result;
    enum job_state state;
    int started;
    int refs;
    job **deps;
    int ndeps;
    job *next;
};

struct pool {
    sy_mutex *mu;
    sy_cond *work;      /* workers sleep here */
    sy_cond *space;     /* blocked submitters */
    sy_cond *done;      /* waiters */
    job *head;          /* queued jobs, highest priority first */
    int queued, running, cap;
    int stopping;
    int nworkers;
    sy_thread **threads;
};

static void unref(job *j) {
    if (--j->refs == 0) {
        free(j->deps);
        free(j);
    }
}

static void enqueue(pool *p, job *j) {
    job **at = &p->head;
    while (*at && (*at)->prio >= j->prio)
        at = &(*at)->next;
    j->next = *at;
    *at = j;
}

/* Take the first job whose dependencies are done. */
static job *take(pool *p) {
    for (job **at = &p->head; *at; at = &(*at)->next) {
        job *j = *at;
        int ready = 1;
        for (int i = 0; i < j->ndeps; i++) {
            if (j->deps[i]->state == JOB_PENDING)
                ready = 0;
            else if (j->deps[i]->state != JOB_DONE)
                j->state = JOB_CANCELLED;
        }
        if (ready || j->state == JOB_CANCELLED) {
            *at = j->next;
            return j;
        }
    }
    return NULL;
}

static void run(pool *p, job *j) {
    p->queued--;
    sy_signal(p->space);
    if (j->state != JOB_CANCELLED) {
        j->started = 1;
        p->running++;
        sy_unlock(p->mu);
        int r = j->fn(j->arg);
        sy_lock(p->mu);
        p->running--;
        j->result = r;
        j->state = r ? JOB_FAILED : JOB_DONE;
    }
    sy_signal(p->done);
    for (int i = 0; i < j->ndeps; i++)
        unref(j->deps[i]);
    unref(j);
}

static void worker(void *arg) {
    pool *p = arg;
    sy_lock(p->mu);
    for (;;) {
        job *j = take(p);
        if (j) {
            run(p, j);
            continue;
        }
        if (p->stopping)
            break;
        sy_wait(p->work, p->mu);
    }
    sy_unlock(p->mu);
}

pool *pool_new(int workers, int queue_cap) {
    if (workers < 1 || queue_cap < 1)
        return NULL;
    pool *p = calloc(1, sizeof *p);
    p->mu = sy_mutex_new();
    p->work = sy_cond_new();
    p->space = sy_cond_new();
    p->done = sy_cond_new();
    p->cap = queue_cap;
    p->nworkers = workers;
    p->threads = calloc(workers, sizeof *p->threads);
    for (int i = 0; i < workers; i++)
        p->threads[i] = sy_thread_start(worker, p);
    return p;
}

job *pool_submit(pool *p, job_fn fn, void *arg, int prio, job *const *deps, int ndeps) {
    sy_lock(p->mu);
    if (p->stopping) {
        sy_unlock(p->mu);
        return NULL;
    }
    if (p->queued >= p->cap)
        sy_wait(p->space, p->mu);
    job *j = calloc(1, sizeof *j);
    j->owner = p;
    j->fn = fn;
    j->arg = arg;
    j->prio = prio;
    j->refs = 2;
    j->ndeps = ndeps;
    j->deps = calloc(ndeps ? ndeps : 1, sizeof *j->deps);
    for (int i = 0; i < ndeps; i++) {
        j->deps[i] = deps[i];
        deps[i]->refs++;
    }
    enqueue(p, j);
    p->queued++;
    sy_signal(p->work);
    sy_unlock(p->mu);
    return j;
}

enum job_state job_wait(job *j) {
    pool *p = j->owner;
    sy_lock(p->mu);
    while (j->state == JOB_PENDING)
        sy_wait(p->done, p->mu);
    sy_unlock(p->mu);
    return j->state;
}

enum job_state job_wait_ms(job *j, unsigned ms) {
    pool *p = j->owner;
    sy_lock(p->mu);
    if (j->state == JOB_PENDING)
        sy_wait_until(p->done, p->mu, sy_now_ms() + ms);
    enum job_state s = j->state;
    sy_unlock(p->mu);
    return s;
}

int job_result(job *j) {
    return j->result;
}

int job_cancel(job *j) {
    pool *p = j->owner;
    sy_lock(p->mu);
    int ok = !j->started && j->state == JOB_PENDING;
    if (ok)
        j->state = JOB_CANCELLED;
    sy_unlock(p->mu);
    return ok;
}

void job_release(job *j) {
    unref(j);
}

void pool_wait_idle(pool *p) {
    sy_lock(p->mu);
    while (p->queued || p->running)
        sy_wait(p->done, p->mu);
    sy_unlock(p->mu);
}

void pool_shutdown(pool *p, enum stop_mode mode) {
    sy_lock(p->mu);
    if (p->stopping) {
        sy_unlock(p->mu);
        return;
    }
    p->stopping = 1;
    if (mode == STOP_ABORT)
        for (job *j = p->head; j; j = j->next)
            j->state = JOB_CANCELLED;
    sy_broadcast(p->work);
    sy_unlock(p->mu);
    for (int i = 0; i < p->nworkers; i++)
        sy_thread_join(p->threads[i]);
}

void pool_free(pool *p) {
    pool_shutdown(p, STOP_DRAIN);
    sy_cond_free(p->work);
    sy_cond_free(p->space);
    sy_cond_free(p->done);
    sy_mutex_free(p->mu);
    free(p->threads);
    free(p);
}
