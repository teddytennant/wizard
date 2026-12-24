from bindery import spool
from random import Random
from functools import cache
from fractions import Fraction
import heapq
r = Random(98121)
M = 10**12

def check(jobs, order):
    copy = jobs.copy()
    cost = time = 0
    for i in order:
        _,d,w = jobs[i]
        time += d
        cost += w*time
    assert spool(jobs) == (cost, order) and jobs == copy

def exhaustive(jobs):
    @cache
    def best(left):
        if not left: return 0, []
        load = sum(jobs[i][2] for i in left)
        def first(i):
            cost, tail = best(left-{i})
            return cost+load*jobs[i][1], [i]+tail
        return min(first(i) for i in left if jobs[i][0] not in left)
    check(jobs, best(frozenset(range(len(jobs))))[1])

for n in range(13):
    for _ in range(45):
        jobs = [None]*n
        ids = r.sample(range(n),n)
        for j,i in enumerate(ids):
            jobs[i] = (r.choice([-1,-1]+ids[:j]), r.choice([1,2,M,M-1]), r.choice([0,1,2,3,M,M-1]))
        exhaustive(jobs)

m = 30000
ids = r.sample(range(2*m),2*m)
jobs = [None]*(2*m)
# Every remaining spine suffix through the rush job outweighs any side job per tick.
for i,(a,b) in enumerate(zip(ids,ids[m:])):
    jobs[a] = (ids[i-1] if i else -1, r.randint(1,20), M if i==m-1 else 0)
    jobs[b] = (a, r.randint(1,20), r.randrange(10001))
check(jobs, ids[:m]+sorted(ids[m:], key=lambda i:(Fraction(-jobs[i][2],jobs[i][1]),i)))

# Independent two-job lots: splitting any lot delays a strictly denser second job.
lots = []
for a,b in zip(ids,ids[m:]):
    d = M-r.randrange(2000)
    jobs[a], jobs[b] = (-1,d-1,0), (a,1,d-1)
    lots.append((-(d-1),a,b))  # density 1 - 1/d
check(jobs, [i for _,a,b in sorted(lots) for i in (a,b)])

# Equal rates per tick: only the evolving ready set matters.
kids = [[] for _ in jobs]
ready = []
for j,i in enumerate(ids):
    p = ids[r.randrange(j)] if j and r.randrange(3) else -1
    jobs[i] = (p,i+1,i+1)
    if p < 0: heapq.heappush(ready,i)
    else: kids[p].append(i)
order = []
while ready:
    order.append(heapq.heappop(ready))
    for i in kids[order[-1]]: heapq.heappush(ready,i)
check(jobs, order)
open("_passed", "w").close()
