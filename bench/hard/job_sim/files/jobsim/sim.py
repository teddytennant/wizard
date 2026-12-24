"""The clock. At each instant, in this order:

1. jobs that finish now are done, in worker order
2. workers retiring now leave (a busy one finishes its job first)
3. cancellations due now take effect, in input order
4. jobs arriving now join the queue, in declaration order
5. free workers are handed ready jobs
"""
from .priority import effective


def find_job(plan, name):
    for job in plan.jobs:
        if job.name == name:
            return job
    return None


def cancel(plan, job, now, out):
    """Cancel a job and everything that needs it. A running job is stopped."""
    if job is None or job.state in ("done", "cancelled"):
        return
    if job.state == "running":
        for worker in plan.workers:
            if worker.job is job:
                worker.job = None
    job.state = "cancelled"
    out.write("%d cancel %s\n" % (now, job.name))
    for other in plan.jobs:
        if job.name in other.deps:
            cancel(plan, other, now, out)


def is_ready(plan, job):
    if job.state != "waiting":
        return False
    return all(find_job(plan, d).state == "done" for d in job.deps)


def group_full(plan, group):
    if group is None or group not in plan.limits:
        return False
    running = [j for j in plan.jobs if j.state == "running" and j.group == group]
    return len(running) >= plan.limits[group]


def dispatch(plan, now, out):
    """Offer ready jobs, most urgent first, to the first free worker able to
    run them. A job that cannot go now does not hold back the ones behind it."""
    ready = [j for j in plan.jobs if is_ready(plan, j)]
    ready.sort(key=lambda j: (-effective(plan, j), j.arrive, j.name))
    for job in ready:
        if group_full(plan, job.group):
            continue
        for worker in plan.workers:
            if worker.job is None and not worker.retired and worker.can_run(job):
                worker.job = job
                job.state = "running"
                job.started = now
                job.worker = worker
                out.write("%d start %s %s\n" % (now, job.name, worker.name))
                break


def work_left(plan):
    if any(j.state in ("new", "running") for j in plan.jobs):
        return True
    return False


def simulate(plan, out):
    now = 0
    last_event = max([t for t, _ in plan.cancels + plan.retires], default=0)
    while work_left(plan) or now <= last_event:
        for worker in plan.workers:
            job = worker.job
            if job is not None and job.started + job.duration == now:
                job.state = "done"
                worker.job = None
                out.write("%d done %s %s\n" % (now, job.name, worker.name))
        for when, name in plan.retires:
            if when == now:
                for worker in plan.workers:
                    if worker.name == name:
                        worker.retired = True
        for when, name in plan.cancels:
            if when == now:
                cancel(plan, find_job(plan, name), now, out)
        for job in plan.jobs:
            if job.arrive == now and job.state == "new":
                job.state = "waiting"
                if any(find_job(plan, d).state == "cancelled" for d in job.deps):
                    cancel(plan, job, now, out)
        dispatch(plan, now, out)
        now += 1
    stuck = [j.name for j in plan.jobs if j.state == "waiting"]
    for name in stuck:
        out.write("stuck %s\n" % name)
    done = sum(1 for j in plan.jobs if j.state == "done")
    out.write("finished %d of %d\n" % (done, len(plan.jobs)))
