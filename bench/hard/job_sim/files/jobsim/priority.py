"""A job inherits the urgency of whatever is waiting on it."""


def effective(plan, job):
    """The highest priority among the job and everything that depends on it,
    directly or not, leaving out cancelled jobs."""
    best = job.priority
    for other in plan.jobs:
        if job.name in other.deps and other.state != "cancelled":
            best = max(best, effective(plan, other))
    return best
