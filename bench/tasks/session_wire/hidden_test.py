from sessions import batch
from live import Live
from random import Random
from itertools import accumulate

rng = Random(127)
for g in (0,1,4,100):
    live,history,best,remote = Live(g),[],{},{}
    for step in range(1600):
        for _ in range(rng.randrange(6)):
            i = rng.randrange(-15,30)
            e = i,rng.randrange(-4,step//25+1),rng.choice([None,rng.randrange(-36,37),0,2**80]),rng.randrange(-50,51)
            history.append(e); live.push(e)
            if i not in best or e[1]>best[i][1]: best[i]=e
        groups = []
        for t,i,v in sorted((t,i,v) for i,r,t,v in best.values() if t is not None):
            if not groups or t-groups[-1][-1][0]>g: groups.append([])
            groups[-1].append((t,i,v))
        rows,lookup = {},{}
        for group in groups:
            a,b = group[0][0],group[-1][0]
            sums = list(accumulate((v for _,_,v in group),initial=0))
            rows[a] = a,b,len(group),sums[-1],max(sums)
            lookup.update((i,rows[a]) for _,i,_ in group)
        if step%47==0: assert batch(g,iter(history)) == list(rows.values())
        for i in range(-16,31): assert live.at(i)==lookup.get(i)
        diff = [(a,None) for a in sorted(remote.keys()-rows.keys(),reverse=True)]
        diff += [(a,x) for a,x in rows.items() if remote.get(a)!=x]
        fail,seen,error = rng.randrange(len(diff)+1),[],RuntimeError()
        def emit(k,x):
            seen.append((k,x))
            if len(seen)>fail: raise error
            if x is None: del remote[k]
            else: remote[k]=x
        try: live.flush(emit)
        except RuntimeError as exc: assert exc is error and fail<len(diff)
        else: assert fail==len(diff)
        assert seen==diff[:fail+1]

n = 24000
l = Live(2)
for i in range(n):
    l.push((i,0,i*2,1)); l.push((~i,0,-10-i*4,1))
def row(i,j): return (2*i,2*j-2,j-i,j-i,j-i)
def flush():
    out = []
    l.flush(lambda k,x:out.append((k,x)))
    return out
assert flush()==[(-10-i*4,(-10-i*4,-10-i*4,1,1,1)) for i in reversed(range(n))]+[(0,row(0,n))]
for j in range(8000):
    i = rng.randrange(1,n-1)
    l.push((i,2*j+1,None,0))
    assert l.at(n-1)==row(i+1,n) and flush()==[(0,row(0,i)),(2*i+2,row(i+1,n))]
    l.push((i,2*j+2,i*2,1))
    assert flush()==[(2*i+2,None),(0,row(0,n))]
open("_passed", "w").close()
