from margins import wrap
from random import Random
r = Random(792261)

def check(words, expected):
    copy = words[:]
    assert wrap(copy) == expected and copy == words

def brute(words):
    n = len(words)
    good = []
    for bits in range(1 << max(n-1,0)):
        cuts = [i for i in range(1,n) if bits >> (i-1) & 1] + ([n] if n else [])
        cost = start = 0
        for end in cuts:
            line = words[start:end]
            length = sum(w[0] for w in line) + len(line)-1
            _,low,goal,high,_ = line[0]
            if not low <= length <= high:
                break
            cost += (length-goal)**2 + line[-1][-1]
            start = end
        else:
            good.append((cost,len(cuts),cuts))
    if good:
        cost,_,ends = min(good)
        return cost,ends

for n in range(12):
    for _ in range(34):
        words = []
        for i in range(n):
            lo = r.choice([0,1,r.randrange(12)])
            hi = r.randint(lo,20)
            words.append((r.randint(1,5),lo,r.randint(lo,hi),hi,r.randint(-9,6)))
        check(words,brute(words))
for n in range(1,13):
    for fee in (0,-1,-4):
        words = [(1,0,2,9,fee)]*n
        check(words,brute(words))
for delta in (-1,0,1):
    # Equal line counts; a one-unit fee can decide between huge totals.
    words = [(1,0,2,3,delta),(1,0,2,3,0),(1,0,2,3,0),(10,0,10**12,10**12,0)]
    check(words,brute(words))

# Price all incoming lines at each end, keeping whole paths for ties.
for scale in (1,10**8):
    words = []
    best = [(0,0,[])]
    for end in range(1,901):
        w = r.randint(1,8)*scale
        hi = r.randint(10,2000)*scale
        fee = r.randint(-30,30)*scale**2 + r.choice([-1,0,1])
        words.append((w,r.randrange(w+1),r.randint(w,hi),hi,fee))
        options = []
        used = -1
        for i in reversed(range(end)):
            width,lo,goal,cap,_ = words[i]
            used += width+1
            if lo <= used <= cap:
                cost,k,path = best[i]
                options.append((cost+(used-goal)**2+fee,k+1,path+[end]))
        best.append(min(options))
    check(words,(best[-1][0],best[-1][2]))

# Cancel the cheapest remaining charge at every break with its fee. Only
# the two ends around each target can then win, despite the wide margins.
n = 50000
x = [0]
for i in range(n):
    x.append(x[-1] + 2*r.randint(2,9000000))
loss = [0]*(n+1)
lines = [0]*(n+1)
step = [0]*n
words = []
for i in reversed(range(n)):
    j = min(n,i+r.randint(1,4)) if i < 38000 else r.randint(i+1,n)
    k = min(n,j+1)
    point = (x[j]+x[k])//2 + (r.choice([0,0,0,-1,1]) if j != k else 0)
    low = max(0,x[r.randint(i,j)]-x[i]-1)
    high = x[r.randint(k,n)]-x[i]-1
    goal = point-x[i]-1
    words.append((x[i+1]-x[i]-1,low,goal,high,-loss[i+1]))
    loss[i],tail,step[i] = min(((x[t]-point)**2,lines[t],t) for t in (j,k))
    lines[i] = tail+1
ends = []
i = 0
while i < n:
    i = step[i]
    ends.append(i)
check(words[::-1], (loss[0],ends))
open("_passed", "w").close()
