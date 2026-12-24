"""The plan format, one declaration per line:

    worker NAME [label,label]
    limit GROUP N
    job NAME at=T dur=D [pri=P] [needs=a,b] [group=G] [after=x,y]
    cancel T JOB
    retire T WORKER

A job may only name jobs declared above it in after=.
Lines that are blank or start with # are ignored. Anything else that does not
fit is reported as "skip line N" and ignored.
"""
from .model import Job, Plan, Worker


def labels(text):
    return frozenset(x for x in text.split(",") if x and x != "-")


def parse_job(plan, words):
    name = words[1]
    if any(j.name == name for j in plan.jobs):
        raise ValueError("duplicate job")
    fields = dict(w.split("=", 1) for w in words[2:])
    if set(fields) - {"at", "dur", "pri", "needs", "group", "after"}:
        raise ValueError("unknown field")
    arrive = int(fields["at"])
    duration = int(fields["dur"])
    if arrive < 0 or duration < 1:
        raise ValueError("bad time")
    deps = []
    for dep in fields.get("after", "").split(","):
        if not dep or dep in deps:
            continue
        if dep not in [j.name for j in plan.jobs]:
            raise ValueError("unknown dependency")
        deps.append(dep)
    return Job(name, arrive, duration, int(fields.get("pri", "0")),
               labels(fields.get("needs", "")), fields.get("group"), deps)


def parse(lines):
    plan = Plan()
    for number, line in enumerate(lines, 1):
        words = line.split()
        if not words or words[0].startswith("#"):
            continue
        try:
            kind = words[0]
            if kind == "worker" and len(words) in (2, 3):
                if any(w.name == words[1] for w in plan.workers):
                    raise ValueError("duplicate worker")
                plan.workers.append(Worker(words[1], labels(words[2] if len(words) == 3 else "")))
            elif kind == "limit" and len(words) == 3:
                if int(words[2]) < 0:
                    raise ValueError("bad limit")
                plan.limits[words[1]] = int(words[2])
            elif kind == "job" and len(words) >= 2:
                plan.jobs.append(parse_job(plan, words))
            elif kind in ("cancel", "retire") and len(words) == 3:
                when = int(words[1])
                if when < 0:
                    raise ValueError("bad time")
                (plan.cancels if kind == "cancel" else plan.retires).append((when, words[2]))
            else:
                raise ValueError("unknown line")
        except (ValueError, KeyError):
            print("skip line %d" % number)
    return plan
