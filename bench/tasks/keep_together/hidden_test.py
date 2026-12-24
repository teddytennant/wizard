from folios import paginate
from random import Random
r = Random(901215)
mod = 10**9+7

def check(rows, notes, limit, requests, expected):
    data = rows[:],notes[:],requests[:]
    assert paginate(data[0],data[1],limit,data[2]) == expected
    assert data == (rows,notes,requests)

def brute(rows, notes, limit):
    n = len(rows)
    queries = [(a,b) for a in range(n) for b in range(a+1,n+1)]
    queries += r.choices(queries,k=4)
    r.shuffle(queries)
    layouts = []
    for mask in range(1 << (n-1)):
        cuts = [0]+[i for i in range(1,n) if mask >> (i-1) & 1]+[n]
        pages = list(zip(cuts,cuts[1:]))
        for i,j in pages:
            part = rows[i:j]
            used = sum(h for h,k,f in part)+sum(notes[k] for k in {row[1] for row in part})
            if used > limit:
                break
        else:
            layouts.append((sum(rows[j-1][2] for i,j in pages),pages))
    answers = []
    for a,b in queries:
        options = [(fee,i,-j) for fee,pages in layouts for i,j in pages if i <= a and b <= j]
        if options:
            cost,i,end = min(options)
            answers.append((cost,sum(x == cost for x,_,_ in options),i,-end))
        else:
            answers.append(None)
    check(rows,notes,limit,queries,answers)

check([(1,0,0)], [0], 1, [], [])
for n in range(1,11):
    for _ in range(18):
        notes = [r.randrange(6) for i in range(4)]
        rows = [(r.randint(1,4),r.randrange(4),r.randrange(3)) for i in range(n)]
        brute(rows,notes,r.randint(4,24))
brute([(1,0,0)]*10,[10**12],10**12+10)
brute([(1,0,2),(10**12,1,1),(1,0,1)], [1,1], 10**12)

# Irregular short pages: list every legal page and count paths to either side.
n = 6000
notes = [r.randrange(9) for i in range(11)]
rows = [(r.randint(1,5),r.randrange(11),r.choice([0,0,0,1,2])*10**11) for i in range(n)]
ends = [[] for _ in rows]
for i in range(n):
    for j in range(i+1,n+1):
        span = rows[i:j]
        if sum(h for h,k,f in span)+sum(notes[k] for k in {v[1] for v in span}) > 72:
            break
        ends[i].append(j)

def offer(table, i, cost, ways):
    old,count = table[i]
    if cost < old:
        table[i] = cost,ways
    elif cost == old:
        table[i] = cost,(count+ways)%mod

left = [(0,1)]+[(10**30,0)]*n
right = left[::-1]
for i in range(n):
    for j in ends[i]:
        offer(left,j,left[i][0]+rows[j-1][2],left[i][1])
for i in reversed(range(n)):
    for j in ends[i]:
        offer(right,i,right[j][0]+rows[j-1][2],right[j][1])
queries = []
answers = []
for a in range(n):
    b = min(n,a+r.randint(1,16))
    queries.append((a,b))
    choices = []
    i = a
    while i >= 0 and ends[i][-1] >= b:
        for j in ends[i]:
            if j >= b:
                choices.append((left[i][0]+rows[j-1][2]+right[j][0],i,-j,left[i][1]*right[j][1]))
        i -= 1
    if choices:
        fee,start,stop,_ = min(choices)
        answers.append((fee,sum(c for f,i,j,c in choices if f == fee)%mod,start,-stop))
    else:
        answers.append(None)
check(rows,notes,72,queries,answers)

# Every stretch of m rows cites all notes and exactly fills a page. Two
# pages need one cut in [n-m,m] outside (a,b). If none works, both outer
# pages are short; the middle page bounds form a triangle of possible pairs.
n,m = 50000,33000
notes = [r.randint(1,10**8) for _ in range(317)]
rows = [(1,i%317,1) for i in range(n)]
queries = []
answers = []
for _ in range(80000):
    a,b = sorted(r.sample(range(n+1),2))
    queries.append((a,b))
    before = max(0,min(a,m)-(n-m)+1)
    after = max(0,m-max(b,n-m)+1)
    if before+after:
        answers.append((2,before+after,0,m) if after else (2,before,n-m,n))
    elif b-a > m:
        answers.append(None)
    else:
        t = m-(b-a)+1
        answers.append((3,t*(t+1)//2,b-m,b))
check(rows,notes,m+sum(notes),queries,answers)
open("_passed", "w").close()
