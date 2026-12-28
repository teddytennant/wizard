from random import Random
def reject(fn, *args):
    try: fn(*args)
    except ValueError: return
    raise AssertionError(('accepted',args))
from coils import Yard
from fractions import Fraction
r = Random(6143)
g = Yard()
x,back,ahead = dict.fromkeys('ABZ',()),[],[]
reject(g.undo); reject(g.redo)
# Count all four commands in each rejected post, too.
for i in range(5500):
    a,b = r.choices(list(x),k=2)
    if i%4==0 and back:
        g.undo(); ahead.append(x); x = back.pop()
    elif i%4==1 and ahead and r.randrange(2):
        for bad in ('S A 0','M A Z -1','B Z 01 0.99','B X 2 1.0','B A 2 01.00','B A 3 0.1０',
                    'R a','R A ','R  A','M A Z 99999999','B A 2 +1.20','S B 99999999',''):
            reject(g.post,'B A 3 0.01;R A;S A 1;'+bad)
        g.redo(); back.append(x); x = ahead.pop()
    else:
        back.append(x); ahead.clear(); x = x.copy()
        rows,costs = [],[]
        for _ in range(r.randint(1,5)):
            a,b = r.choices(list(x),k=2)
            op = r.choice('BMMSSR') if x[a] else 'B'
            n = r.randint(1,len(x[a]) or 1)
            if op=='B':
                n,p = r.randint(1,22),r.choice([1,3,0,r.randrange(10**18)])
                rows.append(f'B {a} {n} {p//100}.{p%100:02}')
                ends = [round(Fraction(j*p,n)) for j in range(n+1)]
                x[a] += tuple(v-u for u,v in zip(ends,ends[1:]))
            elif op=='R': rows.append(f'R {a}'); x[a] = x[a][::-1]
            else:
                part,x[a] = x[a][:n],x[a][n:]
                if op=='S': rows.append(f'S {a} {n}'); costs.append(sum(part))
                else: rows.append(f'M {a} {b} {n}'); x[b] += part
        assert g.post(';'.join(rows))==tuple(costs)
    for a,v in x.items():
        reject(g.front,a,len(v)+1)
        if v:
            n = r.randint(1,len(v))
            assert g.front(a,n)==sum(v[:n]) and g.front(a,len(v))==sum(v)

g = Yard()
g.post('B A 1000000000000000000 0.03;R A')
assert g.post('S A 500000000000000000')==(1,)
g = Yard()
for i in range(20000): g.post(f'B A 1 {i}.00')
# Four commands, one quote and one undo per iteration after setup.
for i in range(1,13001):
    g.post(f'R A;M A B {20000-i};R B;M B A {20000-i}')
    assert g.front('A',i)==50*i*(i-1)
    g.undo()
open("_passed", "w").close()
