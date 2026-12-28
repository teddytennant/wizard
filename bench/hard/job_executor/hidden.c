#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "executor.h"
#include "sim.h"

#define CHECK(x) do { if (!(x)) { char b[300]; snprintf(b, sizeof b, "line %d: %s", __LINE__, #x); sim_fail(b); } } while (0)

/* a one-shot gate built on the same primitives */
typedef struct { sy_mutex *m; sy_cond *c; int open, entered; } gate;
static gate *gate_new(void) { gate *g = calloc(1, sizeof *g); g->m = sy_mutex_new(); g->c = sy_cond_new(); return g; }
static void gate_free(gate *g) { sy_cond_free(g->c); sy_mutex_free(g->m); free(g); }
static void gate_open(gate *g) { sy_lock(g->m); g->open = 1; sy_broadcast(g->c); sy_unlock(g->m); }
static void gate_pass(gate *g) { sy_lock(g->m); g->entered++; while (!g->open) sy_wait(g->c, g->m); sy_unlock(g->m); }
static int gated(void *a) { gate_pass(a); return 0; }

static int order[64], norder;
static int mark(void *a) { order[norder++] = (int)(intptr_t)a; return 0; }
static int ok(void *a) { if (a) ++*(int *)a; return 0; }
static int bad(void *a) { if (a) ++*(int *)a; return 7; }
#define ID(i) ((void *)(intptr_t)(i))

static job *sub(pool *p, job_fn f, void *a) { job *j = pool_submit(p, f, a, 0, NULL, 0); CHECK(j); return j; }
static job *dep1(pool *p, job_fn f, void *a, job *d) { job *j = pool_submit(p, f, a, 0, &d, 1); CHECK(j); return j; }
static void done_rel(job *j, enum job_state s) { CHECK(job_wait(j) == s); job_release(j); }

static void s_basic(void) {
    CHECK(!pool_new(0, 1)); CHECK(!pool_new(1, 0));
    pool *p = pool_new(3, 4);
    int n = 0, m = 0;
    job *a = sub(p, ok, &n), *b = sub(p, bad, &m);
    CHECK(job_wait(a) == JOB_DONE); CHECK(job_wait(b) == JOB_FAILED); CHECK(job_result(b) == 7);
    CHECK(job_result(a) == 0);
    job_release(a); job_release(b);
    job *prev = sub(p, ok, &n);
    for (int i = 0; i < 12; i++) { job *j = dep1(p, ok, &n, prev); job_release(prev); prev = j; }
    done_rel(prev, JOB_DONE);
    for (int i = 0; i < 10; i++) job_release(sub(p, ok, NULL));
    pool_wait_idle(p);
    CHECK(n == 14 && m == 1);
    pool_free(p);
}

static void s_order(void) {
    pool *p = pool_new(1, 32);
    gate *g = gate_new();
    norder = 0;
    job *first = sub(p, gated, g);
    sim_settle();
    job *j[8];
    j[0] = dep1(p, mark, ID(100), first);          /* ready only when first is done */
    int pr[6] = {0, 5, -1, 5, 0, 9};
    for (int i = 0; i < 6; i++) { j[i + 1] = pool_submit(p, mark, ID(i), pr[i], NULL, 0); CHECK(j[i + 1]); }
    gate_open(g);
    pool_wait_idle(p);
    int want[7] = {5, 1, 3, 0, 4, 100, 2};
    CHECK(norder == 7);
    CHECK(!memcmp(order, want, sizeof want));
    for (int i = 0; i < 7; i++) job_release(j[i]);
    job_release(first);
    pool_free(p); gate_free(g);
}

struct sb { pool *p; int *count; job *h; int returned; };
static void submitter(void *a) { struct sb *s = a; s->h = pool_submit(s->p, ok, s->count, 0, NULL, 0); s->returned = 1; }
static int returned(struct sb *s, int n) { int r = 0; for (int i = 0; i < n; i++) r += s[i].returned; return r; }

static int spawner(void *a) {   /* a job may submit past the cap without blocking */
    pool *p = a;
    for (int i = 0; i < 6; i++) job_release(sub(p, ok, NULL));
    return 0;
}

static void s_capacity(void) {
    pool *p = pool_new(1, 2);
    gate *g = gate_new();
    int n = 0;
    job *run = sub(p, gated, g);
    sim_settle();
    job *q1 = sub(p, ok, &n);
    job *q2 = dep1(p, ok, &n, run);     /* waiting on a dependency still counts */
    struct sb s[4];
    sy_thread *t[4];
    for (int i = 0; i < 4; i++) { s[i] = (struct sb){p, &n, NULL, 0}; t[i] = sy_thread_start(submitter, &s[i]); }
    sim_settle();
    CHECK(returned(s, 4) == 0);
    CHECK(job_cancel(q1) == 1);
    sim_settle();
    CHECK(returned(s, 4) == 1);
    CHECK(job_cancel(q2) == 1);
    sim_settle();
    CHECK(returned(s, 4) == 2);
    gate_open(g);
    for (int i = 0; i < 4; i++) { sy_thread_join(t[i]); CHECK(s[i].h); done_rel(s[i].h, JOB_DONE); }
    CHECK(n == 4);
    job_release(q1); job_release(q2); job_release(run);
    job *sp = sub(p, spawner, p);
    done_rel(sp, JOB_DONE);
    pool_wait_idle(p);
    pool_free(p); gate_free(g);
}

static void s_cap_race(void) {          /* many submitters, cap never exceeded */
    pool *p = pool_new(1, 1);
    gate *g = gate_new();
    int n = 0;
    job *run = sub(p, gated, g);
    sim_settle();
    struct sb s[5];
    sy_thread *t[5];
    for (int i = 0; i < 5; i++) { s[i] = (struct sb){p, &n, NULL, 0}; t[i] = sy_thread_start(submitter, &s[i]); }
    sim_settle();
    CHECK(returned(s, 5) == 1);
    gate_open(g);
    for (int i = 0; i < 5; i++) { sy_thread_join(t[i]); CHECK(s[i].h); done_rel(s[i].h, JOB_DONE); }
    CHECK(n == 5);
    done_rel(run, JOB_DONE);
    pool_free(p); gate_free(g);
}

static void s_fail_deps(void) {
    pool *p = pool_new(2, 16);
    gate *slow = gate_new(), *g = gate_new();
    int ran = 0, x = 0;
    job *s = sub(p, gated, slow);
    job *f = sub(p, gated, g);          /* keep f unfinished while wiring up */
    job *boom = dep1(p, bad, &x, f);
    job *both[3] = {s, boom, s};
    job *c = pool_submit(p, ok, &ran, 0, both, 3); CHECK(c);
    job *d = dep1(p, ok, &ran, c);
    job *dd[2] = {s, s};
    job *e = pool_submit(p, ok, &x, 0, dd, 2); CHECK(e);
    gate_open(g);
    sim_settle();                        /* s is still running */
    CHECK(job_wait_ms(c, 0) == JOB_CANCELLED);
    CHECK(job_wait_ms(d, 0) == JOB_CANCELLED);
    CHECK(job_wait_ms(e, 0) == JOB_PENDING);
    CHECK(job_cancel(c) == 0);
    job *late = dep1(p, ok, &ran, boom);        /* dependency already failed */
    CHECK(job_wait(late) == JOB_CANCELLED);
    job *late2 = dep1(p, ok, &ran, d);
    CHECK(job_wait(late2) == JOB_CANCELLED);
    job_release(c); job_release(boom);
    gate_open(slow);
    done_rel(e, JOB_DONE);
    pool_wait_idle(p);
    CHECK(ran == 0 && x == 2);
    job_release(s); job_release(f); job_release(d); job_release(late); job_release(late2);
    pool_free(p); gate_free(g); gate_free(slow);
}

static void idle_waiter(void *a) { pool_wait_idle(a); }

static void s_cancel(void) {
    pool *p = pool_new(1, 8);
    gate *g = gate_new();
    int ran = 0;
    job *run = sub(p, gated, g);
    sim_settle();
    CHECK(job_cancel(run) == 0);
    job *a = sub(p, ok, &ran);
    job *b = dep1(p, ok, &ran, a);
    job *c = dep1(p, ok, &ran, b);
    CHECK(job_cancel(a) == 1);
    CHECK(job_cancel(a) == 0);
    CHECK(job_wait(c) == JOB_CANCELLED); CHECK(job_wait(b) == JOB_CANCELLED);
    CHECK(job_cancel(b) == 0);
    job *q = sub(p, ok, &ran);
    gate_open(g);
    CHECK(job_wait(run) == JOB_DONE);
    CHECK(job_cancel(run) == 0);
    pool_wait_idle(p);
    CHECK(ran == 1);
    job_release(a); job_release(b); job_release(c); job_release(q); job_release(run);
    /* cancelling the last queued job wakes wait_idle */
    gate *h = gate_new(), *k = gate_new();
    pool *p2 = pool_new(2, 8);
    job *r2 = sub(p2, gated, h);
    job *w = dep1(p2, ok, &ran, r2);
    sy_thread *t = sy_thread_start(idle_waiter, p2);
    sim_settle();
    CHECK(job_cancel(w) == 1);
    gate_open(h);
    sy_thread_join(t);
    job_release(r2); job_release(w);
    pool_free(p); pool_free(p2); gate_free(g); gate_free(h); gate_free(k);
}

struct nest { pool *p; int depth, *count; };
static int nest(void *a) {
    struct nest *n = a;
    ++*n->count;
    if (!n->depth) return 0;
    struct nest kid = {n->p, n->depth - 1, n->count};
    job *x = sub(n->p, nest, &kid);
    job *y = dep1(n->p, ok, n->count, x);
    CHECK(job_wait(y) == JOB_DONE);
    CHECK(job_wait(x) == JOB_DONE);
    job_release(x); job_release(y);
    return 0;
}
static void s_nested(void) {
    for (int w = 1; w <= 2; w++) {
        pool *p = pool_new(w, 1);
        int count = 0, count2 = 0;
        struct nest n = {p, 3, &count}, m = {p, 2, &count2};
        job *a = sub(p, nest, &n), *b = sub(p, nest, &m);
        done_rel(a, JOB_DONE); done_rel(b, JOB_DONE);
        CHECK(count == 7 && count2 == 5);
        pool_free(p);
    }
}

struct w { job *target; enum job_state got; };
static int wait_job(void *a) { struct w *w = a; w->got = job_wait(w->target); return 0; }

static void s_help_later(void) {
    pool *p = pool_new(2, 8);
    gate *g = gate_new();
    int n = 0;
    job *b = sub(p, gated, g);
    struct w w = {b, JOB_PENDING};
    job *a = sub(p, wait_job, &w);
    sim_settle();
    job *d = sub(p, ok, &n);            /* only the waiting worker can run it */
    sim_settle();
    CHECK(n == 1);
    job *e = dep1(p, ok, &n, d);
    sim_settle();
    CHECK(n == 2);
    CHECK(job_wait_ms(a, 0) == JOB_PENDING);
    gate_open(g);
    done_rel(a, JOB_DONE);
    CHECK(w.got == JOB_DONE);
    job_release(b); job_release(d); job_release(e);
    pool_free(p); gate_free(g);
}

struct tm { pool *p; int *n; };
static int timed_in_job(void *a) {
    struct tm *t = a;
    job *kid = sub(t->p, ok, t->n);
    uint64_t t0 = sy_now_ms();
    CHECK(job_wait_ms(kid, 50) == JOB_PENDING);
    CHECK(sy_now_ms() - t0 >= 50);
    CHECK(*t->n == 0);
    job_release(kid);
    return 0;
}
static void late_open(void *a) {
    gate *g = a;
    sy_mutex *m = sy_mutex_new(); sy_cond *c = sy_cond_new();
    sy_lock(m);
    uint64_t t = sy_now_ms() + 30;
    while (!sy_wait_until(c, m, t)) ;
    sy_unlock(m);
    sy_cond_free(c); sy_mutex_free(m);
    gate_open(g);
}
static void s_timed(void) {
    pool *p = pool_new(1, 8);
    gate *g = gate_new();
    int n = 0;
    job *r = sub(p, gated, g);
    uint64_t t0 = sy_now_ms();
    CHECK(job_wait_ms(r, 20) == JOB_PENDING);
    CHECK(sy_now_ms() - t0 >= 20 && sy_now_ms() - t0 < 200);
    job *other = sub(p, ok, NULL);
    sy_thread *t = sy_thread_start(late_open, g);
    CHECK(job_wait_ms(r, 100000) == JOB_DONE);
    CHECK(sy_now_ms() - t0 < 5000);
    sy_thread_join(t);
    done_rel(other, JOB_DONE);
    struct tm tm = {p, &n};
    done_rel(sub(p, timed_in_job, &tm), JOB_DONE);
    pool_wait_idle(p);
    CHECK(n == 1);
    job_release(r);
    pool_free(p); gate_free(g);
}

struct sd { pool *p; enum stop_mode mode; int *finished; int saw, returned; };
static void stopper(void *a) { struct sd *s = a; pool_shutdown(s->p, s->mode); s->saw = *s->finished; s->returned = 1; }
struct chain { pool *p; gate *g; int *n, *finished, *refused; job *kid; };
static int grand(void *a) { ++*((struct chain *)a)->n; return 0; }
static int parent_job(void *a) {
    struct chain *c = a;
    gate_pass(c->g);
    c->kid = pool_submit(c->p, grand, c, 0, NULL, 0);
    if (c->kid) {
        job *k2 = pool_submit(c->p, grand, c, 0, &c->kid, 1);
        if (k2) job_release(k2); else ++*c->refused;
    } else
        ++*c->refused;
    ++*c->finished;
    return 0;
}

static void s_drain(void) {
    pool *p = pool_new(2, 2);
    gate *g = gate_new(), *g2 = gate_new();
    int n = 0, finished = 0, refused = 0;
    struct chain c = {p, g, &n, &finished, &refused, NULL};
    job *par = sub(p, parent_job, &c);
    job *other = sub(p, gated, g2);
    sim_settle();
    job *q1 = dep1(p, ok, &n, par), *q2 = dep1(p, ok, &n, q1);
    struct sb s = {p, &n, NULL, 0};
    sy_thread *bs = sy_thread_start(submitter, &s);
    sim_settle();
    CHECK(!s.returned);
    struct sd a = {p, STOP_DRAIN, &finished, 0, 0}, b = a;
    sy_thread *t1 = sy_thread_start(stopper, &a), *t2 = sy_thread_start(stopper, &b);
    sim_settle();
    CHECK(s.returned && !s.h);
    CHECK(!a.returned && !b.returned);
    CHECK(!pool_submit(p, ok, &n, 0, NULL, 0));
    gate_open(g);
    sim_settle();
    CHECK(!a.returned && !b.returned);   /* other is still running */
    gate_open(g2);
    sy_thread_join(t1); sy_thread_join(t2); sy_thread_join(bs);
    CHECK(a.saw == 1 && b.saw == 1);
    CHECK(refused == 0 && c.kid);
    CHECK(n == 4);
    CHECK(!pool_submit(p, ok, &n, 0, NULL, 0));
    pool_shutdown(p, STOP_ABORT);
    done_rel(c.kid, JOB_DONE); done_rel(q2, JOB_DONE);
    job_release(q1); job_release(par); job_release(other);
    pool_free(p); gate_free(g); gate_free(g2);
}

static void s_abort(void) {
    for (int upgrade = 0; upgrade < 2; upgrade++) {
        pool *p = pool_new(1, 4);
        gate *g = gate_new();
        int n = 0, finished = 0, refused = 0;
        struct chain c = {p, g, &n, &finished, &refused, NULL};
        job *par = sub(p, parent_job, &c);
        sim_settle();
        job *q1 = sub(p, ok, &n), *q2 = dep1(p, ok, &n, par);
        struct sd d = {p, STOP_DRAIN, &finished, 0, 0}, a = {p, STOP_ABORT, &finished, 0, 0};
        sy_thread *t1 = NULL, *t2;
        if (upgrade) { t1 = sy_thread_start(stopper, &d); sim_settle(); CHECK(job_wait_ms(q1, 0) == JOB_PENDING); }
        t2 = sy_thread_start(stopper, &a);
        sim_settle();
        CHECK(job_wait_ms(q1, 0) == JOB_CANCELLED);
        CHECK(job_wait_ms(q2, 0) == JOB_CANCELLED);
        CHECK(!a.returned);
        gate_open(g);
        sy_thread_join(t2);
        CHECK(a.saw == 1);
        if (t1) { sy_thread_join(t1); CHECK(d.saw == 1); }
        CHECK(n == 0 && refused == 1 && !c.kid);
        done_rel(par, JOB_DONE);
        job_release(q1); job_release(q2);
        pool_free(p); gate_free(g);
    }
}

struct ww { job *j; unsigned ms; enum job_state got; int result; };
static void outside_waiter(void *a) {
    struct ww *w = a;
    w->got = w->ms ? job_wait_ms(w->j, w->ms) : job_wait(w->j);
    w->result = job_result(w->j);
    job_release(w->j);
}
static void s_outlive(void) {
    pool *p = pool_new(2, 8);
    gate *g = gate_new();
    int n = 0;
    job *r = sub(p, gated, g);
    job *x = dep1(p, bad, &n, r), *y = dep1(p, ok, &n, r), *z = dep1(p, ok, &n, x);
    struct ww w1 = {x, 0, 0, 0}, w2 = {y, 100000, 0, 0}, w3 = {z, 0, 0, 0};
    sy_thread *t1 = sy_thread_start(outside_waiter, &w1), *t2 = sy_thread_start(outside_waiter, &w2),
              *t3 = sy_thread_start(outside_waiter, &w3);
    sim_settle();
    gate_open(g);
    pool_free(p);
    CHECK(job_wait(r) == JOB_DONE);
    CHECK(job_wait_ms(r, 5) == JOB_DONE);
    CHECK(job_cancel(r) == 0);
    CHECK(job_result(r) == 0);
    job_release(r);
    sy_thread_join(t1); sy_thread_join(t2); sy_thread_join(t3);
    CHECK(w1.got == JOB_FAILED && w1.result == 7);
    CHECK(w2.got == JOB_DONE);
    CHECK(w3.got == JOB_CANCELLED);
    gate_free(g);
}

#define N 14
struct rj { int runs, fail, ndeps, dep[3], cancel_ok; job *h; struct rj *all; };
static int rnd_job(void *a) {
    struct rj *r = a;
    r->runs++;
    for (int i = 0; i < r->ndeps; i++) {
        struct rj *d = &r->all[r->dep[i]];
        CHECK(d->runs == 1 && !d->fail);
    }
    return r->fail;
}
static unsigned lr;
static unsigned r_(unsigned n) { lr = lr * 1103515245u + 12345u; return (lr >> 16) % n; }
struct canc { struct rj *all; int which[4]; };
static void canceller(void *a) {
    struct canc *c = a;
    for (int i = 0; i < 4; i++) c->all[c->which[i]].cancel_ok += job_cancel(c->all[c->which[i]].h);
}
static void s_random(void) {
    static unsigned graph;
    lr = ++graph * 2654435761u;
    pool *p = pool_new(1 + r_(3), 3 + r_(20));
    struct rj r[N] = {0};
    for (int i = 0; i < N; i++) {
        r[i].all = r;
        r[i].fail = r_(8) == 0;
        r[i].ndeps = i ? r_(4) : 0;
        job *d[3];
        for (int k = 0; k < r[i].ndeps; k++) { r[i].dep[k] = r_(i); d[k] = r[r[i].dep[k]].h; }
        r[i].h = pool_submit(p, rnd_job, &r[i], (int)r_(3), d, r[i].ndeps);
        CHECK(r[i].h);
    }
    struct canc c1 = {r, {r_(N), r_(N), r_(N), r_(N)}}, c2 = {r, {c1.which[0], r_(N), c1.which[2], r_(N)}};
    sy_thread *t1 = sy_thread_start(canceller, &c1), *t2 = sy_thread_start(canceller, &c2);
    pool_wait_idle(p);
    sy_thread_join(t1); sy_thread_join(t2);
    for (int i = 0; i < N; i++) {
        enum job_state s = job_wait_ms(r[i].h, 0);
        CHECK(s != JOB_PENDING);
        CHECK(r[i].cancel_ok <= 1);
        int blocked = 0;
        for (int k = 0; k < r[i].ndeps; k++) blocked |= job_wait_ms(r[r[i].dep[k]].h, 0) != JOB_DONE;
        if (s == JOB_CANCELLED) { CHECK(r[i].runs == 0); CHECK(blocked || r[i].cancel_ok == 1); }
        else { CHECK(r[i].runs == 1); CHECK(!blocked && !r[i].cancel_ok); CHECK(s == (r[i].fail ? JOB_FAILED : JOB_DONE)); }
    }
    for (int i = 0; i < N; i++) job_release(r[i].h);
    pool_free(p);
}

int main(int argc, char **argv) {
    struct { const char *name; void (*fn)(void); int seeds; } all[] = {
        {"basic", s_basic, 100}, {"order", s_order, 100}, {"capacity", s_capacity, 200},
        {"capacity race", s_cap_race, 150}, {"failed dependencies", s_fail_deps, 200}, {"cancel", s_cancel, 150},
        {"nested waits", s_nested, 100}, {"helping", s_help_later, 200}, {"timed wait", s_timed, 150},
        {"drain", s_drain, 300}, {"abort", s_abort, 200}, {"handles outlive pool", s_outlive, 300},
        {"random graphs", s_random, 400},
    };
    for (unsigned i = 0; i < sizeof all / sizeof *all; i++) {
        sim_name = all[i].name;
        for (int s = 1; s <= all[i].seeds; s++)
            sim_run(s, all[i].fn);
        printf("ok %s\n", all[i].name);
        fflush(stdout);
    }
    printf("PASS %s\n", argc > 1 ? argv[1] : "");
    return 0;
}
