from studio import Track
from random import Random


r = Random(61245)
for n in [1, 2, 9, 64, 107]:
    t = Track(n)
    history = [[0]*n]
    for j in range(1, 801):
        v = r.choice([j-1, j-1, r.randrange(j)])
        lo = r.randrange(n)
        hi = r.randrange(lo+1,n+1)
        if j%5 == 0:
            lo, hi = 0, n
        new = history[v].copy()
        if r.randrange(3):
            a, b = r.randrange(-2,3), r.choice([1,-1,0,7,-7,2**80+1])
            assert t.gain(v,lo,hi,a,b) == j
            new[lo:hi] = [a*x+b for x in new[lo:hi]]
        else:
            w = r.randrange(j)
            assert t.punch(v,lo,hi,w) == j
            new[lo:hi] = history[w][lo:hi]
        history.append(new)
        for u in (j, v, r.randrange(j+1)):
            xs = history[u][lo:hi]
            peak = max(map(abs,xs))
            assert t.read(u,lo,hi) == (sum(xs), sum(x*x for x in xs), peak,
                                       lo+list(map(abs,xs)).index(peak))
            lo = r.randrange(n)
            hi = r.randrange(lo+1,n+1)

# Alternating spikes, then punch from many old branches under pending gains.
n, stride, k = 10**12, 94000123, 10000
t = Track(n)
for i in range(k):
    p = i*stride
    assert t.gain(i,p,p+1,1,(-1)**i) == i+1
for i in range(1,5001):
    w = k+3*i-2
    assert t.gain(k,0,n,-2,i) == w
    assert t.punch(w, stride, n-1, 2*i) == w+1
    assert t.gain(w+1,0,n,-1,i) == w+2
    # First stride and last sample restored to twice the original; the
    # middle has i-1 positive spikes and i negative ones before inversion.
    m = n-1-stride
    assert t.read(w+2,0,n) == (3+m*i, 4+m*i*i+4*i-1, i+1, 0 if i==1 else stride)
open("_passed", "w").close()
