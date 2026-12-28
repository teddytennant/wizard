from heapq import heappop, heappush

from .priority import effective


class Sim:
    def __init__(self, plan, out):
        self.out = out
        self.jobs = plan.jobs
        self.workers = plan.workers
        self.limits = plan.limits
        self.index = {j.name: i for i, j in enumerate(plan.jobs)}
        n = len(plan.jobs)
        self.children = [[] for _ in range(n)]
        self.parents = [[self.index[d] for d in j.deps] for j in plan.jobs]
        self.missing = [len(p) for p in self.parents]
        for i, ps in enumerate(self.parents):
            for p in ps:
                self.children[p].append(i)
        self.eff = effective(self.jobs, self.children)

        labels = sorted({x for j in plan.jobs for x in j.needs} | {x for w in plan.workers for x in w.labels})
        bit = {x: 1 << i for i, x in enumerate(labels)}
        self.need = [sum(bit[x] for x in j.needs) for j in plan.jobs]
        self.wmask = [sum(bit[x] for x in w.labels) for w in plan.workers]
        self.free = {}  # worker label mask -> heap of free worker indices
        for i, m in enumerate(self.wmask):
            heappush(self.free.setdefault(m, []), i)
        self.fits = {m: [h for have, h in self.free.items() if have & m == m] for m in set(self.need)}

        self.running = {}  # group -> count, limited groups only
        self.queues = {}  # (group, mask) -> heap of (key, job)
        self.masks_of = {}  # group -> masks it has queues for
        self.heads = {}  # mask -> heap of (key, job, group)
        self.busy = {}  # worker index -> job index
        self.finishing = []  # heap of (time, worker index, job index)

    # ready jobs

    def group_of(self, i):
        g = self.jobs[i].group
        return g if g in self.limits else None

    def full(self, g):
        return g is not None and self.running.get(g, 0) >= self.limits[g]

    def top(self, g, m):
        q = self.queues[g, m]
        while q and self.jobs[q[0][1]].state != "waiting":
            heappop(q)
        return q[0] if q else None

    def offer(self, g, m):
        entry = self.top(g, m)
        if entry and not self.full(g):
            heappush(self.heads.setdefault(m, []), (entry[0], entry[1], g))

    def key(self, i):
        job = self.jobs[i]
        return (-self.eff[i], job.arrive, job.name)

    def ready(self, i):
        g, m = self.group_of(i), self.need[i]
        q = self.queues.get((g, m))
        if q is None:
            q = self.queues[g, m] = []
            self.masks_of.setdefault(g, []).append(m)
        entry = (self.key(i), i)
        heappush(q, entry)
        if q[0] == entry:
            self.offer(g, m)

    def released(self, g):
        if g is not None:
            self.running[g] -= 1
            for m in self.masks_of.get(g, ()):
                self.offer(g, m)

    def best(self, m):
        heap = self.heads[m]
        while heap:
            key, i, g = heap[0]
            entry = self.top(g, m)
            if entry and entry[1] == i and entry[0] == key and not self.full(g):
                return heap[0]
            heappop(heap)
        return None

    def dispatch(self, now):
        while True:
            pick = None
            for m, heap in self.heads.items():
                if not heap:
                    continue
                free = [h for h in self.fits[m] if h]
                if not free:
                    continue
                head = self.best(m)
                if head and (pick is None or head[0] < pick[0]):
                    pick = (head[0], head[1], head[2], m, min(free, key=lambda h: h[0]))
            if pick is None:
                return
            _, i, g, m, workers = pick
            w = heappop(workers)
            job, worker = self.jobs[i], self.workers[w]
            job.state = "running"
            job.started = now
            job.worker = w
            self.busy[w] = i
            heappush(self.finishing, (now + job.duration, w, i))
            if g is not None:
                self.running[g] = self.running.get(g, 0) + 1
            heappop(self.queues[g, m])
            heappop(self.heads[m])
            self.offer(g, m)
            self.out.write("%d start %s %s\n" % (now, job.name, worker.name))

    # events

    def free_worker(self, w):
        del self.busy[w]
        if not self.workers[w].retired:
            heappush(self.free[self.wmask[w]], w)

    def finish(self, now):
        while self.finishing and self.finishing[0][0] <= now:
            _, w, i = heappop(self.finishing)
            job = self.jobs[i]
            if job.state != "running" or self.busy.get(w) != i:
                continue
            job.state = "done"
            self.free_worker(w)
            self.out.write("%d done %s %s\n" % (now, job.name, self.workers[w].name))
            self.released(self.group_of(i))
            for c in self.children[i]:
                self.missing[c] -= 1
                if not self.missing[c] and self.jobs[c].state == "waiting":
                    self.ready(c)

    def retire(self, w):
        worker = self.workers[w]
        if not worker.retired:
            worker.retired = True
            heap = self.free[self.wmask[w]]
            if w in heap:
                heap.remove(w)
                heap.sort()

    def cancel(self, i, now):
        stack = [i]
        hit = False
        while stack:
            i = stack.pop()
            job = self.jobs[i]
            if job.state in ("done", "cancelled"):
                continue
            was, job.state = job.state, "cancelled"
            hit = True
            self.out.write("%d cancel %s\n" % (now, job.name))
            if was == "running":
                self.free_worker(job.worker)
                self.released(self.group_of(i))
            stack.extend(reversed(self.children[i]))
        return hit

    def reprioritise(self):
        eff = effective(self.jobs, self.children)
        moved = eff != self.eff
        self.eff = eff
        # heads are rebuilt even if no priority moved: a cancelled job may have been one
        self.heads = {}
        for (g, m), q in self.queues.items():
            if moved:
                q[:] = sorted((self.key(i), i) for _, i in q if self.jobs[i].state == "waiting")
            self.offer(g, m)


def simulate(plan, out):
    sim = Sim(plan, out)
    jobs = plan.jobs
    arrivals = {}
    for i, job in enumerate(jobs):
        arrivals.setdefault(job.arrive, []).append(i)
    retires, cancels = {}, {}
    windex = {w.name: i for i, w in enumerate(plan.workers)}
    for when, name in plan.retires:
        if name in windex:
            retires.setdefault(when, []).append(windex[name])
    for when, name in plan.cancels:
        if name in sim.index:
            cancels.setdefault(when, []).append(sim.index[name])
    times = sorted(set(arrivals) | set(retires) | set(cancels), reverse=True)

    while times or sim.finishing:
        now = times[-1] if times else sim.finishing[0][0]
        if sim.finishing and sim.finishing[0][0] < now:
            now = sim.finishing[0][0]
        if times and times[-1] == now:
            times.pop()
        sim.finish(now)
        for w in retires.get(now, ()):
            sim.retire(w)
        changed = False
        for i in cancels.get(now, ()):
            changed |= sim.cancel(i, now)
        if changed:
            sim.reprioritise()
        for i in arrivals.get(now, ()):
            if jobs[i].state == "new":
                jobs[i].state = "waiting"
                if not sim.missing[i]:
                    sim.ready(i)
        sim.dispatch(now)
    for job in jobs:
        if job.state == "waiting":
            out.write("stuck %s\n" % job.name)
    done = sum(1 for j in jobs if j.state == "done")
    out.write("finished %d of %d\n" % (done, len(jobs)))
