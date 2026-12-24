#include <stdlib.h>
#include "executor.h"
#include "sync.h"

struct job {
    pool *owner;
    job_fn fn;
    void *arg;
    int prio, result, started, refs, waiting;
    enum job_state state;
    job **succ;            /* jobs that depend on this one, one ref each */
    int nsucc, csucc;
    job *prev, *next;      /* list of jobs not yet started */
    job *rnext;            /* ready queue */
    job *cnext;            /* cancellation worklist */
};

struct pool {
    sy_mutex *mu;
    sy_cond *changed;
    job *pending, *ready;
    int queued, running, cap;
    int stopping, abort, stopped;
    int refs;              /* the owner plus one per live job */
    int nworkers, nids;
    int *ids;
    sy_thread **threads;
};

static void unlock(pool *p) {
    int dead = p->refs == 0;
    sy_unlock(p->mu);
    if (dead) {
        sy_cond_free(p->changed);
        sy_mutex_free(p->mu);
        free(p->ids);
        free(p->threads);
        free(p);
    }
}

static void unref(job *j) {
    if (--j->refs == 0) {
        j->owner->refs--;
        free(j->succ);
        free(j);
    }
}

static int from_job(pool *p) {
    int me = sy_self();
    for (int i = 0; i < p->nids; i++)
        if (p->ids[i] == me)
            return 1;
    return 0;
}

static void push_ready(pool *p, job *j) {
    job **at = &p->ready;
    while (*at && (*at)->prio >= j->prio)
        at = &(*at)->rnext;
    j->rnext = *at;
    *at = j;
}

static void leave_queue(pool *p, job *j) {
    if (j->prev) j->prev->next = j->next;
    else p->pending = j->next;
    if (j->next) j->next->prev = j->prev;
    for (job **at = &p->ready; *at; at = &(*at)->rnext)
        if (*at == j) {
            *at = j->rnext;
            break;
        }
    p->queued--;
}

/* j has reached a final state: release or cancel whatever depends on it. */
static void finish(pool *p, job *j) {
    job *work = j;
    j->cnext = NULL;
    while (work) {
        job *cur = work;
        work = cur->cnext;
        for (int i = 0; i < cur->nsucc; i++) {
            job *s = cur->succ[i];
            if (s->state == JOB_PENDING) {
                if (cur->state != JOB_DONE) {
                    s->state = JOB_CANCELLED;
                    leave_queue(p, s);
                    s->cnext = work;
                    work = s;      /* keeps the pool's ref until processed */
                } else if (--s->waiting == 0) {
                    push_ready(p, s);
                }
            }
            unref(s);
        }
        cur->nsucc = 0;
        unref(cur);                /* the pool's ref */
    }
    sy_broadcast(p->changed);
}

static void run_one(pool *p) {
    job *j = p->ready;
    leave_queue(p, j);
    j->started = 1;
    p->running++;
    sy_broadcast(p->changed);
    sy_unlock(p->mu);
    int r = j->fn(j->arg);
    sy_lock(p->mu);
    p->running--;
    j->result = r;
    j->state = r ? JOB_FAILED : JOB_DONE;
    finish(p, j);
}

static void worker(void *arg) {
    pool *p = arg;
    sy_lock(p->mu);
    p->ids[p->nids++] = sy_self();
    for (;;) {
        if (p->ready)
            run_one(p);
        else if (p->stopping && !p->queued && !p->running)
            break;
        else
            sy_wait(p->changed, p->mu);
    }
    sy_broadcast(p->changed);
    sy_unlock(p->mu);
}

pool *pool_new(int workers, int queue_cap) {
    if (workers < 1 || queue_cap < 1)
        return NULL;
    pool *p = calloc(1, sizeof *p);
    p->mu = sy_mutex_new();
    p->changed = sy_cond_new();
    p->cap = queue_cap;
    p->refs = 1;
    p->nworkers = workers;
    p->ids = calloc(workers, sizeof *p->ids);
    p->threads = calloc(workers, sizeof *p->threads);
    for (int i = 0; i < workers; i++)
        p->threads[i] = sy_thread_start(worker, p);
    return p;
}

job *pool_submit(pool *p, job_fn fn, void *arg, int prio, job *const *deps, int ndeps) {
    sy_lock(p->mu);
    int inside = from_job(p);
    while (!inside && !p->stopping && p->queued >= p->cap)
        sy_wait(p->changed, p->mu);
    if (p->stopping && !(inside && !p->abort)) {
        sy_unlock(p->mu);
        return NULL;
    }
    job *j = calloc(1, sizeof *j);
    j->owner = p;
    j->fn = fn;
    j->arg = arg;
    j->prio = prio;
    j->refs = 1;
    p->refs++;
    for (int i = 0; i < ndeps; i++)
        if (deps[i]->state == JOB_FAILED || deps[i]->state == JOB_CANCELLED)
            j->state = JOB_CANCELLED;
    if (j->state == JOB_PENDING) {
        j->refs++;
        for (int i = 0; i < ndeps; i++) {
            job *d = deps[i];
            if (d->state != JOB_PENDING)
                continue;
            if (d->nsucc == d->csucc) {
                d->csucc = d->csucc ? d->csucc * 2 : 4;
                d->succ = realloc(d->succ, d->csucc * sizeof *d->succ);
            }
            d->succ[d->nsucc++] = j;
            j->refs++;
            j->waiting++;
        }
        j->next = p->pending;
        if (p->pending) p->pending->prev = j;
        p->pending = j;
        p->queued++;
        if (!j->waiting)
            push_ready(p, j);
        sy_broadcast(p->changed);
    }
    sy_unlock(p->mu);
    return j;
}

enum job_state job_wait(job *j) {
    pool *p = j->owner;
    sy_lock(p->mu);
    int inside = from_job(p);
    while (j->state == JOB_PENDING) {
        if (inside && p->ready)
            run_one(p);
        else
            sy_wait(p->changed, p->mu);
    }
    enum job_state s = j->state;
    sy_unlock(p->mu);
    return s;
}

enum job_state job_wait_ms(job *j, unsigned ms) {
    pool *p = j->owner;
    sy_lock(p->mu);
    uint64_t deadline = sy_now_ms() + ms;
    while (j->state == JOB_PENDING && !sy_wait_until(p->changed, p->mu, deadline))
        ;
    enum job_state s = j->state;
    sy_unlock(p->mu);
    return s;
}

int job_result(job *j) {
    pool *p = j->owner;
    sy_lock(p->mu);
    int r = j->result;
    sy_unlock(p->mu);
    return r;
}

static int cancel_locked(pool *p, job *j) {
    if (j->started || j->state != JOB_PENDING)
        return 0;
    j->state = JOB_CANCELLED;
    leave_queue(p, j);
    finish(p, j);
    return 1;
}

int job_cancel(job *j) {
    pool *p = j->owner;
    sy_lock(p->mu);
    int r = cancel_locked(p, j);
    sy_unlock(p->mu);
    return r;
}

void job_release(job *j) {
    pool *p = j->owner;
    sy_lock(p->mu);
    unref(j);
    unlock(p);
}

void pool_wait_idle(pool *p) {
    sy_lock(p->mu);
    while (p->queued || p->running)
        sy_wait(p->changed, p->mu);
    sy_unlock(p->mu);
}

void pool_shutdown(pool *p, enum stop_mode mode) {
    sy_lock(p->mu);
    int first = !p->stopping;
    p->stopping = 1;
    if (mode == STOP_ABORT) {
        p->abort = 1;
        while (p->pending)
            cancel_locked(p, p->pending);
    }
    sy_broadcast(p->changed);
    if (first) {
        sy_unlock(p->mu);
        for (int i = 0; i < p->nworkers; i++)
            sy_thread_join(p->threads[i]);
        sy_lock(p->mu);
        p->stopped = 1;
        sy_broadcast(p->changed);
    }
    while (!p->stopped)
        sy_wait(p->changed, p->mu);
    sy_unlock(p->mu);
}

void pool_free(pool *p) {
    pool_shutdown(p, STOP_DRAIN);
    sy_lock(p->mu);
    p->refs--;
    unlock(p);
}
