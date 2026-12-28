class Worker:
    def __init__(self, name, labels):
        self.name = name
        self.labels = labels
        self.job = None
        self.retired = False

    def can_run(self, job):
        return job.needs <= self.labels


class Job:
    def __init__(self, name, arrive, duration, priority, needs, group, deps):
        self.name = name
        self.arrive = arrive
        self.duration = duration
        self.priority = priority
        self.needs = needs
        self.group = group
        self.deps = deps
        self.state = "new"  # new, waiting, running, done, cancelled
        self.started = None
        self.worker = None


class Plan:
    def __init__(self):
        self.workers = []  # in declaration order
        self.jobs = []  # in declaration order
        self.limits = {}  # group name -> most jobs of it running at once
        self.cancels = []  # (time, job name), in input order
        self.retires = []  # (time, worker name), in input order
