from random import Random
def reject(fn, *args):
    try: fn(*args)
    except ValueError: return
    raise AssertionError(('accepted',args))
from rig import Rig
r = Random(77438)
n = 27
g = Rig(n)
par, pose, stack = [0]*(n+1), [(0,0,0,0)]*(n+1), []
def path(k):
    while k:
        yield k
        k = par[k]
reject(g.undo)
for i in [-1,n+1]: reject(g.pose,i)
# 28 poses per round, plus up to 11 edits every eighth round.
for t in range(3900):
    i,j = r.randint(1,n),r.randint(0,n)
    if stack and r.random()<.36:
        g.undo(); par,pose = stack.pop()
    elif t%8==0:
        for line in ('P 0 1','P 1 28','P 1 -1','P 2 02','D 1 +2 0 0 1','P 1 0\n',
                     'D 2 0 -0 2 1','D 1 2 3 4 1','D 1 1 1 0 2','P 1  0','P ١ 2'):
            reject(g.edit,line)
    elif t%2:
        line = f'P {i} {j}'
        if i in path(j): reject(g.edit,line)
        else:
            stack.append((par[:],pose[:]))
            g.edit(line); par[i] = j
    else:
        stack.append((par[:],pose[:]))
        a,b,d,h = r.randint(-20,20),r.randint(-20,20),r.randrange(4),r.randrange(2)
        g.edit(f'D {i} {a} {b} {d} {h}')
        x,y,u,v = pose[i]
        # Conjugate the local edit into world space; work in Gaussian integers.
        def move(z):
            z = (z-complex(x,y))*1j**(-u)
            if v: z = z.conjugate()
            z = (z.conjugate() if h else z)*1j**d + complex(a,b)
            return (z.conjugate() if v else z)*1j**u + complex(x,y)
        for k,(X,Y,U,V) in enumerate(pose):
            if i in path(k):
                z = move(complex(X,Y))
                w = move(complex(X,Y)+1j**U)-z
                pose[k] = int(z.real),int(z.imag),(1,1j,-1,-1j).index(w),V^h
    assert [g.pose(k) for k in range(n+1)] == pose, t

n = 31000
g = Rig(n)
for i in range(4,n+1): g.edit(f'P {i} {i-1}')
x = 0
for i in range(13000):
    j = 1+i%2
    g.edit(f'P 3 {j}')
    reject(g.edit,f'P {j} {n}')
    g.edit(f'D {j} {10**16-i} 0 0 0')
    x += 10**16-i
    assert g.pose(n-i) == (x,0,0,0)
    if i%3==0: g.undo(); g.undo(); x -= 10**16-i
open("_passed", "w").close()
