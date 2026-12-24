#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <ucontext.h>
#include "sim.h"

enum { RUN, ON_MUTEX, ON_COND, ON_JOIN, ON_SETTLE, DONE };
struct sy_mutex { int owner; };
struct sy_cond { int unused; };
struct sy_thread { int id; };
#define MAXT 64
#define STACK (192 * 1024)
static struct th {
    ucontext_t ctx;
    char *stack;
    void (*fn)(void *);
    void *arg;
    int state, joined, timed, timed_out, prio;
    void *on;
    uint64_t deadline;
} T[MAXT];
static int nt, cur, pct;
static long steps;
static uint64_t rng, now_ms, run_seed;
static ucontext_t sched;
const char *sim_name = "";
extern long live_allocs;

void sim_fail(const char *why) {
    printf("FAIL scenario %s, seed %llu: %s\n", sim_name, (unsigned long long)run_seed, why);
    fflush(stdout);
    _Exit(1);
}
static uint32_t rnd(uint32_t n) {
    rng ^= rng << 13; rng ^= rng >> 7; rng ^= rng << 17;
    return (uint32_t)(rng >> 11) % n;
}
static void swtch(void) {
    if (swapcontext(&T[cur].ctx, &sched)) sim_fail("swapcontext");
}
static void yield_(void) { T[cur].state = RUN; swtch(); }
static void block(int state, void *on) { T[cur].state = state; T[cur].on = on; swtch(); }
static void wake_on(int state, void *on) {
    for (int i = 0; i < nt; i++)
        if (T[i].state == state && T[i].on == on) T[i].state = RUN;
}
static void tramp(void) {
    T[cur].fn(T[cur].arg);
    T[cur].state = DONE;
    wake_on(ON_JOIN, (void *)(intptr_t)(cur + 1));
    swtch();
}
static int spawn(void (*fn)(void *), void *arg) {
    if (nt == MAXT) sim_fail("too many threads");
    struct th *t = &T[nt];
    memset(t, 0, sizeof *t);
    t->fn = fn; t->arg = arg; t->state = RUN;
    t->prio = rnd(1000);
    t->stack = malloc(STACK);
    getcontext(&t->ctx);
    t->ctx.uc_stack.ss_sp = t->stack;
    t->ctx.uc_stack.ss_size = STACK;
    t->ctx.uc_link = &sched;
    makecontext(&t->ctx, tramp, 0);
    return nt++;
}
static void body_tramp(void *p) { ((void (*)(void))p)(); }

void sim_run(uint64_t seed, void (*body)(void)) {
    run_seed = seed;
    rng = seed * 0x9E3779B97F4A7C15ull + 0x1234567;
    for (int i = 0; i < 8; i++) rnd(2);
    pct = seed % 2;
    nt = 0; steps = 0; now_ms = 1000;
    long before = live_allocs;
    spawn(body_tramp, (void *)body);
    for (;;) {
        int run[MAXT], n = 0, live = 0, settle = -1;
        if (++steps > 400000) sim_fail("no progress after 400000 steps (spinning or livelock)");
        /* spurious wakeup */
        if (rnd(12) == 0) {
            int w[MAXT], m = 0;
            for (int i = 0; i < nt; i++) if (T[i].state == ON_COND) w[m++] = i;
            if (m) T[w[rnd(m)]].state = RUN;
        }
        for (int i = 0; i < nt; i++) {
            if (T[i].state == RUN) run[n++] = i;
            if (T[i].state != DONE) live++;
            if (T[i].state == ON_SETTLE) settle = i;
        }
        if (!live) break;
        if (!n && settle >= 0) { T[settle].state = RUN; continue; }
        if (!n) {
            uint64_t min = 0;
            for (int i = 0; i < nt; i++)
                if (T[i].state == ON_COND && T[i].timed && (!min || T[i].deadline < min)) min = T[i].deadline;
            if (!min) sim_fail("deadlock: every thread is blocked");
            if (min > now_ms) now_ms = min;
            for (int i = 0; i < nt; i++)
                if (T[i].state == ON_COND && T[i].timed && T[i].deadline <= now_ms) T[i].state = RUN;
            continue;
        }
        int pick = run[rnd(n)];
        if (pct) {
            for (int i = 0; i < n; i++) if (T[run[i]].prio > T[pick].prio || !i) pick = run[i];
            if (rnd(15) == 0) T[pick].prio = rnd(1000);
        }
        cur = pick;
        swapcontext(&sched, &T[cur].ctx);
    }
    for (int i = 0; i < nt; i++) {
        if (i && !T[i].joined) sim_fail("a thread was never joined");
        free(T[i].stack);
    }
    if (live_allocs != before) sim_fail("memory leaked after the pool was freed and every handle released");
}
void sim_settle(void) { block(ON_SETTLE, NULL); }

sy_mutex *sy_mutex_new(void) { return calloc(1, sizeof(sy_mutex)); }
void sy_mutex_free(sy_mutex *m) {
    if (m->owner) sim_fail("freed a locked mutex");
    for (int i = 0; i < nt; i++)
        if (T[i].state == ON_MUTEX && T[i].on == m) sim_fail("freed a mutex in use");
    free(m);
}
static void acquire(sy_mutex *m) {
    while (m->owner) {
        if (m->owner == cur + 1) sim_fail("locked a mutex twice on one thread");
        block(ON_MUTEX, m);
    }
    m->owner = cur + 1;
}
void sy_lock(sy_mutex *m) { yield_(); acquire(m); }
static void release(sy_mutex *m) {
    if (m->owner != cur + 1) sim_fail("unlocked a mutex it does not own");
    m->owner = 0;
    wake_on(ON_MUTEX, m);
}
void sy_unlock(sy_mutex *m) { release(m); yield_(); }
sy_cond *sy_cond_new(void) { return calloc(1, sizeof(sy_cond)); }
void sy_cond_free(sy_cond *c) {
    for (int i = 0; i < nt; i++)
        if (T[i].state == ON_COND && T[i].on == c) sim_fail("freed a condition variable with waiters");
    free(c);
}
void sy_wait(sy_cond *c, sy_mutex *m) {
    volatile char probe = *(volatile char *)c; (void)probe;
    release(m);
    T[cur].timed = 0;
    block(ON_COND, c);
    acquire(m);
}
int sy_wait_until(sy_cond *c, sy_mutex *m, uint64_t deadline_ms) {
    volatile char probe = *(volatile char *)c; (void)probe;
    release(m);
    if (deadline_ms > now_ms) {
        T[cur].timed = 1;
        T[cur].deadline = deadline_ms;
        block(ON_COND, c);
        T[cur].timed = 0;
    } else
        yield_();
    acquire(m);
    return now_ms >= deadline_ms;
}
void sy_signal(sy_cond *c) {
    volatile char probe = *(volatile char *)c; (void)probe;
    int w[MAXT], n = 0;
    for (int i = 0; i < nt; i++) if (T[i].state == ON_COND && T[i].on == c) w[n++] = i;
    if (n) T[w[rnd(n)]].state = RUN;
    yield_();
}
void sy_broadcast(sy_cond *c) {
    volatile char probe = *(volatile char *)c; (void)probe;
    wake_on(ON_COND, c);
    yield_();
}
sy_thread *sy_thread_start(void (*fn)(void *), void *arg) {
    sy_thread *t = malloc(sizeof *t);
    t->id = spawn(fn, arg);
    yield_();
    return t;
}
void sy_thread_join(sy_thread *t) {
    int i = t->id;
    free(t);
    yield_();
    while (T[i].state != DONE) block(ON_JOIN, (void *)(intptr_t)(i + 1));
    T[i].joined = 1;
}
int sy_self(void) { return cur + 1; }
uint64_t sy_now_ms(void) { yield_(); return now_ms; }
