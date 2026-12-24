from random import Random
from van import tour
r = Random(37211)
mod = 10**9+7

def check(jobs, e, w, fee):
    order = sorted(range(len(jobs)), key=jobs.__getitem__)
    values = {}
    for mask in range(1 << len(order)):
        ids = tuple(i for i in order if mask >> i & 1)
        money = sum(jobs[i][3] for i in ids)
        for a,b in zip(ids,ids[1:]):
            d = jobs[b][2]-jobs[a][2]
            if jobs[a][1]+max(e*d,-w*d) > jobs[b][0]:
                break
            money -= fee*abs(d)
        else:
            values[ids] = money
    best = max(values.values())
    wins = [ids for ids,v in values.items() if v == best]
    copy = jobs[:]
    assert tour(copy,e,w,fee) == (best,len(wins),list(min(wins))) and copy == jobs

for n in range(12):
    for _ in range(32):
        jobs = [(s,s+r.randint(1,5),r.randrange(-3,4),r.randrange(-2,7))
                for s in r.choices(range(30),k=n)]
        check(jobs,r.randint(1,5),r.randint(1,5),r.randrange(3))
check([(0,1,-10**12,10**12),(2,3,10**12,10**12)]*3,10**6,1,10**6)

# Rich contracts: skipping even one round costs more than all bonuses and
# travel combined. Staying near the same post always works. Only price neighbors.
posts = [i*90123-10**12+900 for i in range(7)]
jobs = [(t,t+10**7-r.randint(1,9)*90123,x+r.randint(-900,900),10**12-r.randrange(10**6))
        for t in range(0,7000*10**7,10**7) for x in posts]
r.shuffle(jobs)
future, link = {}, {}
for layer in zip(*[iter(sorted(range(len(jobs)),key=jobs.__getitem__,reverse=True))]*7):
    current = {}
    for i in layer:
        _,end,x,pay = jobs[i]
        options = {j:v-4*abs(jobs[j][2]-x) for j,(v,c) in future.items()
                   if end+max(2*(jobs[j][2]-x),3*(x-jobs[j][2])) <= jobs[j][0]}
        high = max(options.values(),default=0)
        ties = [j for j,v in options.items() if v == high]
        link[i] = min(ties,default=None)
        current[i] = pay+high, sum(future[j][1] for j in ties)%mod if ties else 1
    future = current
best = max(v for v,c in future.values())
wins = [i for i,(v,c) in future.items() if v == best]
path = [min(wins)]
while link[path[-1]] is not None:
    path.append(link[path[-1]])
assert tour(jobs,2,3,4) == (best,sum(future[i][1] for i in wins)%mod,path)
# Optional zero-pay doubles at each stop; empty wins the prefix tie.
jobs = [(2*i,2*i+1,i,0) for i in range(25000)]*2
assert tour(jobs,1,1,0) == (0,pow(3,25000,mod),[])
open("_passed", "w").close()
