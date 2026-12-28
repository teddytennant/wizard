from feed import changes
from random import Random


r = Random(142)
keys = [b'',b'\0',b'\0\0',b'a',b'a\0',b'aa',b'z',b'\xff',b'\xff\0']
for i in range(300):
    cuts = sorted(r.sample(range(-12,15),r.randrange(27)))
    events = []
    for _ in range(r.randrange(120)):
        t = r.randrange(-10,11)
        a,b = sorted(r.sample(keys,2))
        if r.randrange(3):
            events.append((t,r.choice(keys),None,r.choice([None,b'',b'',b'x',b'y'])))
        else:
            events.append((t,a,b,None))
    expected = []
    prev = dict.fromkeys(keys)
    newest = sorted(events,key=lambda e:e[0])[::-1]
    for t in cuts:
        for k in keys:
            v = next((v for s,a,b,v in newest if s<=t and
                      (k==a if b is None else a<=k<b)),None)
            if v != prev[k]:
                expected.append((t,k,v))
                prev[k] = v
    assert changes(iter(events),cuts) == expected

n = 30000
ks = [i.to_bytes(4,'big') for i in range(n+1)]
rows = [(0,k,None,b'x') for k in ks]
# Wide, nested intervals whose first effective deletion varies by key.
rows += [(n-i,ks[i],ks[n],None) for i in range(n)]
rows += [(n-i,ks[i],None,b'x') for i in range(0,n,2)]
rows += [(n+1+i,ks[n],None,b'x') for i in range(n)]
expected = [(0,k,b'x') for k in ks]
for i in reversed(range(n)):
    if i%2:
        expected.append((n-i,ks[i],None))
        if i+1<n:
            expected.append((n-i,ks[i+1],None))
assert changes(iter(rows),list(range(2*n+1))) == expected
open("_passed", "w").close()
