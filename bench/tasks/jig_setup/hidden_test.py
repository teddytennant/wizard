from random import Random
def reject(fn, *args):
    try: fn(*args)
    except ValueError: return
    raise AssertionError(('accepted',args))
from jig import Jig
r = Random(82933)
def spans(rows):
    edges = [[] for _ in caps]
    for i,p,j,q,c in rows:
        edges[i].append((j,p,q,c)); edges[j].append((i,q,p,c))
    result = {}
    for i,m in enumerate(caps):
        if i in result: continue
        solutions = []
        for x in range(m+1):
            pos,todo = {i:x},[i]
            while todo:
                u = todo.pop()
                for v,p,q,c in edges[u]:
                    y,z = divmod(c-p*pos[u],q)
                    if z or not 0<=y<=caps[v] or pos.get(v,y)!=y: break
                    if v not in pos: pos[v]=y; todo.append(v)
                else: continue
                break
            else: solutions.append(pos)
        if not solutions: return None
        for k in solutions[0]:
            xs = sorted(s[k] for s in solutions)
            result[k] = xs[0],xs[min(1,len(xs)-1)]-xs[0],len(xs)
    return result

for _ in range(24):
    caps = [r.randrange(30) for i in range(12)]
    target = [r.randint(0,c) for c in caps]
    g,hist = Jig(caps[:]),[[]]
    reject(g.undo); reject(g.span,-1)
    for t in range(500):
        if t%19==0:
            for bad in ('','0:0,1:2=0','01:1,2:1=3','0:2,2:+1=3','-1:1,2:1=0',
                        '0:1,12:2=3','1:1,2:1=0\n','0:-0,1:2=0','0:1,1:1=２'):
                reject(g.fit,'0:1,0:1=0;'+bad)
        elif len(hist)>1 and r.random()<.41:
            g.undo(); hist.pop()
        else:
            rows = []
            for _ in range(r.choice([1,1,2,4])):
                a,b = r.choices(range(12),k=2)
                p,q = r.choices([-3,-2,-1,1,1,2,5],k=2)
                rows.append((a,p,b,q,p*target[a]+q*target[b]+(r.randrange(4)==0)))
            card = ';'.join(f'{i}:{p},{j}:{q}={c}' for i,p,j,q,c in rows)
            if spans(hist[-1]+rows): g.fit(card); hist.append(hist[-1]+rows)
            else: reject(g.fit,card)
        expected = spans(hist[-1])
        assert all(g.span(k)==v for k,v in expected.items()), t

# Per link: one setup row, three more rows, two spans and two undos.
m,n = 10**18,18500
g = Jig([m]*n)
for i in range(1,n): g.fit(f'{i}:1,{i-1}:-1=1')
for i in range(n-1,0,-1):
    reject(g.fit,f'0:2,{i}:-1=0;{i}:2,0:-1={3*i+1}')
    g.fit(f'0:2,{i}:-1=0')
    assert g.span(i)==(2*i,0,1)
    g.undo(); g.undo()
    assert g.span(0)==(0,1,m-i+2)
open("_passed", "w").close()
