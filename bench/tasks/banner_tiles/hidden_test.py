from banner import Banner
from random import Random
r = Random(130902)
mod = 10**9+7

def brute(cols):
    # Generate sets of disjoint ads by deciding the first unused cell.
    n = len(cols)
    free = {2*i+k for i,(mask,*_) in enumerate(cols) for k in (0,1) if not mask >> k & 1}
    codes = [0]*n
    scores = {}
    def visit(cells, total):
        if not cells:
            scores[tuple(codes)] = total
            return
        x = min(cells)
        rest = cells-{x}
        visit(rest,total)
        j,k = divmod(x,2)
        for y in (x^1,x+2):
            if y in rest:
                code = 4 if y == x^1 else 1 << k
                codes[j] += code
                visit(rest-{y},total+cols[j][3 if code == 4 else 1+k])
                codes[j] -= code
    visit(free,0)
    best = max(scores.values())
    wins = [p for p,v in scores.items() if v == best]
    return best,len(wins),min(wins),max(wins)

def column():
    return (r.choice([0,0,0,0,1,2,3]),r.randint(-1,3),r.randint(-1,3),r.randint(-1,3))

def compare(sign, expected):
    value,count,first,last = expected
    for i in range(len(first)):
        assert sign.read(i) == (value,count,first[i],last[i])

for n in range(1,8):
    cols = [(0,0,0,0)]*n
    original = cols[:]
    sign = Banner(original)
    for _ in range(80):
        compare(sign,brute(cols))
        i = r.randrange(n)
        cols[i] = column()
        sign.edit(i,cols[i])
    assert original == [(0,0,0,0)]*n

# Rebuild from the right after edits, keeping full strings even across long ties.
def solve(cols):
    tails = {0:(0,1,'','')}
    for blocked,a,b,c in reversed(cols):
        prev = {}
        for taken in range(4):
            if taken & blocked:
                continue
            opts = []
            for code,gain in enumerate((0,a,b,a+b,c)):
                if (3 if code == 4 else code) & (taken | blocked) or code%4 not in tails:
                    continue
                score,count,lo,hi = tails[code%4]
                opts.append((score+gain,count,str(code)+lo,str(code)+hi))
            best = max(v[0] for v in opts)
            wins = [v for v in opts if v[0] == best]
            prev[taken] = (best,sum(v[1] for v in wins)%mod,
                           min(v[2] for v in wins),max(v[3] for v in wins))
        tails = prev
    score,count,lo,hi = tails[0]
    return score,count,list(map(int,lo)),list(map(int,hi))

cols = [(0,0,0,0)]*211
sign = Banner(cols[:])
for _ in range(65):
    compare(sign,solve(cols))
    for j in range(7):
        i = r.randrange(len(cols))
        m,a,b,c = column()
        cols[i] = (m,a*10**11,b*10**11,c*10**11)
        sign.edit(i,cols[i])

# Move a blocked column. Even runs use pairs of horizontal ads. Odd runs
# must align the two leftover cells to sell one upright, at any even offset.
n = 16000
open_col = (0,3,3,1)
sign = Banner([open_col]*n)
def run(size, offset):
    k,odd = divmod(size,2)
    low = 4 if odd and offset == size-1 else 3*(1-offset%2)
    high = (4 if offset == 0 else 3*(offset%2)) if odd else low
    return 6*k+odd,k+1 if odd else 1,low,high

for _ in range(8000):
    wall = r.randrange(n)
    sign.edit(wall,(3,10**12,10**12,10**12))
    for i in (r.randrange(n),r.choice([wall,0,n-1])):
        a,b,c,d = run(wall,i)
        e,f,g,h = run(n-1-wall,i-wall-1)
        pair = (c,d) if i < wall else (g,h) if i > wall else (0,0)
        assert sign.read(i) == (a+e,b*f%mod,*pair)
    sign.edit(wall,open_col)
open("_passed", "w").close()
