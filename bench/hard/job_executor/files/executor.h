/* A fixed-size thread pool with priorities, job dependencies and cancellation.
 *
 * The comments here are the contract. Every function may be called from any
 * thread, including from inside a job, unless it says otherwise.
 */
#ifndef EXECUTOR_H
#define EXECUTOR_H

typedef struct pool pool;
typedef struct job job;
typedef int (*job_fn)(void *arg);   /* 0 means success, anything else failure */

enum job_state { JOB_PENDING, JOB_DONE, JOB_FAILED, JOB_CANCELLED };
enum stop_mode { STOP_DRAIN, STOP_ABORT };

/* workers >= 1 and queue_cap >= 1, otherwise NULL. */
pool *pool_new(int workers, int queue_cap);

/* Queue fn(arg). Returns a handle the caller must pass to job_release exactly
 * once, or NULL if the pool no longer accepts the submit.
 *
 * Capacity: a job is "queued" from the moment it is accepted until it starts
 * running or is cancelled, whether or not its dependencies are satisfied. A
 * submit from a thread that is not running a job of this pool blocks while
 * queue_cap jobs are queued. A submit made by a job of this pool never blocks,
 * and may push the count past queue_cap.
 *
 * Dependencies: the job may start only after all ndeps jobs in deps are
 * JOB_DONE. As soon as any of them ends JOB_FAILED or JOB_CANCELLED, this job
 * becomes JOB_CANCELLED without running (and so on down the chain), even if
 * other dependencies are still unfinished. deps may hold finished jobs and
 * duplicates. All of them belong to this pool. The caller may release them as
 * soon as pool_submit returns.
 *
 * Order: a free worker takes the ready job with the highest prio; among equal
 * prio, the one that became ready first.
 *
 * Shutdown: once pool_shutdown has started, submits return NULL, including
 * ones already blocked on capacity. The one exception: while a STOP_DRAIN is
 * in progress, submits made by jobs of this pool are still accepted. */
job *pool_submit(pool *p, job_fn fn, void *arg, int prio, job *const *deps, int ndeps);

/* Block until the job is finished and return its state (never JOB_PENDING).
 * A job of this pool may wait on another job of the same pool without tying up
 * its worker: while the job it waits for is unfinished, its thread runs other
 * ready jobs (in the usual order), and sleeps only when none is ready. So a
 * one-worker pool can run a job that submits children and waits for them.
 * (Jobs never wait on themselves or in a cycle.) */
enum job_state job_wait(job *j);

/* Like job_wait but gives up after ms milliseconds and returns JOB_PENDING.
 * Never runs other jobs. */
enum job_state job_wait_ms(job *j, unsigned ms);

/* What fn returned. Only meaningful once the job is JOB_DONE or JOB_FAILED. */
int job_result(job *j);

/* Cancel a job that has not started. Returns 1 if this call cancelled it (it
 * will never run, and its dependents are cancelled), 0 if it was already
 * running or finished. A cancelled job stops counting against queue_cap. */
int job_cancel(job *j);

/* Give up a handle. Does not cancel the job. All memory is freed once the pool
 * is freed and every handle has been released. */
void job_release(job *j);

/* Block until nothing is queued or running. Not called from a job. */
void pool_wait_idle(pool *p);

/* STOP_DRAIN runs every accepted job (dependencies still apply) and STOP_ABORT
 * cancels every job that has not started. Both let running jobs finish, and
 * return only after the worker threads are joined. May be called more than
 * once and from several threads at once; every call returns only when the pool
 * has stopped. STOP_ABORT during a STOP_DRAIN cancels what is still queued.
 * Not called from a job. */
void pool_shutdown(pool *p, enum stop_mode mode);

/* pool_shutdown(p, STOP_DRAIN) if needed, then free the pool. No thread may be
 * inside a pool_* call on p at this point. Job handles outlive the pool:
 * job_wait, job_wait_ms, job_result and job_release keep working, including in
 * a thread that was already waiting when pool_free was called. job_cancel on
 * such a handle returns 0. */
void pool_free(pool *p);

#endif
