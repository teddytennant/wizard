from review import merge
from random import Random


def oracle(base, left, right):
    # Represent bytes and inter-byte gaps on separate lattice sites.
    components = []
    for s,edits in enumerate([left,right]):
        for i,(a,b,d) in enumerate(edits):
            sites = set(range(2*a+1,2*b)) or {2*a}
            comp = [(s,i,a,b,d)]
            for old,items in components[:]:
                if old & sites:
                    components.remove((old,items))
                    sites.update(old)
                    comp.extend(items)
            components.append((sites,comp))
    out = [b'']*3
    conflicts = []
    pos = 0
    for sites,items in sorted(components,key=lambda c:min(c[0])):
        a = min(sites)//2
        b = (max(sites)+1)//2
        out = [x+base[pos:a] for x in out]
        chunks = [base[a:b],base[a:b]]
        for s,_,lo,hi,d in sorted(items,reverse=True):
            chunks[s] = chunks[s][:lo-a]+d+chunks[s][hi-a:]
        x,y = chunks
        chunks.append(y if x==base[a:b] else x)
        if len({x,y,base[a:b]}) == 3:
            conflicts.append(((a,b),)+tuple((len(p),len(p)+len(q)) for p,q in zip(out,chunks)))
        out = [p+q for p,q in zip(out,chunks)]
        pos = b
    return out[2]+base[pos:],conflicts


r = Random(127)
for _ in range(1400):
    base = r.randbytes(r.randrange(45))
    sides = []
    for s in range(2):
        side = []
        i = 0
        while i<=len(base):
            j = min(len(base),i+r.randrange(5))
            side.append((i,j,r.choice([b'',b'\x00',base[i:j],r.randbytes(5)])))
            i = j+r.randrange(3)
        sides.append(side)
    assert merge(base,*sides) == oracle(base,*sides)

n = 35000
left = [(2*i,2*i+2,b'X') for i in range(n)]
right = [(a+1,b+1,b'Y') for a,b,_ in left]
size = 2*n+1
assert merge(b'Z'*size,left,right) == (b'X'*n+b'Z',
    [((0,size),(0,n+1),(0,n+1),(0,n+1))])
right = [(a+2*n,b+2*n,v) for a,b,v in left]
assert merge(b'Z'*(4*n),left,right) == (b'X'*(2*n),[])
open("_passed", "w").close()
