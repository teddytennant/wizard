"""Blind edit-stream repairs in better.py's (prompt, files, grader) format."""

TASKS = {}

_CHECK = """from random import Random
def reject(fn, *args):
    try: fn(*args)
    except ValueError: return
    raise AssertionError(('accepted',args))
"""

TASKS["stage_rig"] = (
    """Repair Rig(n) for a 2D stage designer. Nodes 1..n initially hang directly
from world 0 with identity poses. pose(i) returns the world map of i as
(x,y,r,f): reflect local points across the horizontal axis if f=1, then rotate
r quarter turns counterclockwise (0..3), then translate by (x,y). Integer grid.

edit(line) accepts exactly one command, single ASCII spaces, canonical decimal
integers (no plus, leading zeros, negative zero or non-ASCII digits):
 D i x y r f   apply this map in i's OWN current coordinates: new world map =
               old world map composed with this map (this map acts first).
               All descendants follow rigidly; their relative poses don't change.
 P i j         remount i directly under j, keeping ALL world poses unchanged.
Can't edit 0, create cycles or reference missing nodes. undo() reverses the
last successful edit, including no-ops. Raise ValueError on malformed or illegal
commands, invalid pose IDs and undo underflow; errors never change anything.
Support 40k nodes and 120k calls, |translations| <= 10**16 per edit. Aim for
polylog time per call even for deep nesting and large moving subtrees.""",
    {
        "rig.py": r"""class Rig:
    def __init__(self,n):
        self.parent = [0]*(n+1)
        self.maps = [(0,0,0,0)]*(n+1)
        self.history = []
    def pose(self,i): return self.maps[i]
    def edit(self,line):
        op, node, *args = line.split()
        i = int(node)
        self.history.append((i,self.parent[i],self.maps[i]))
        if op == 'P': self.parent[i] = int(args[0])
        else: self.maps[i] = tuple(map(int,args))
    def undo(self):
        i,p,m = self.history.pop()
        self.parent[i],self.maps[i] = p,m
""",
    },
    _CHECK
    + r"""from rig import Rig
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
""",
)

TASKS["jig_setup"] = (
    """Fix Jig(limits) for configuring linked machine slides. Slide i (zero-based)
can take any integer position 0..limits[i] inclusive. fit(card) imposes one
or more simultaneous gear constraints in addition to all previous cards.
Card syntax: rows 'i:p,j:q=c' separated by semicolons, no whitespace. All
numbers canonical ASCII decimal integers (no redundant zeroes, -0 or plus).
Each row means p*position[i]+q*position[j]=c. Both coefficients must be
nonzero; i=j allowed. Require a joint integer solution. undo() removes the
last accepted card even if redundant. span(i) returns (minimum, spacing,
count) of DISTINCT feasible positions on that slide over all solutions
(an arithmetic progression; use spacing 0 for a singleton).

Raise ValueError on bad syntax, invalid slide IDs, zero coefficients,
infeasibility or undo underflow. No partial changes or history on error.
Handle 30k slides, 150k calls/rows, absolute input values up to 10**18.
Need polylog work per row/query even alternating fit and undo on a big
assembly; don't enumerate positions or accumulate enormous rational numbers.""",
    {
        "jig.py": r"""class Jig:
    def __init__(self,limits):
        self.limits = limits
        self.cards = []
    def fit(self,card):
        for row in card.split(';'):
            a,b,c = row.replace('=',',').split(',')
            i,p = map(int,a.split(':'))
            j,q = map(int,b.split(':'))
            self.cards.append((i,p,j,q,int(c)))
    def undo(self): self.cards.pop()
    def span(self,i):
        for a,p,b,q,c in self.cards:
            if i==a==b and p+q: return c//(p+q),0,1
        return 0,1,self.limits[i]+1
""",
    },
    _CHECK
    + r"""from jig import Jig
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
""",
)

TASKS["pedal_tape"] = (
    """Repair Tape() in piano.py. play(data: bytes) appends one take (zero or
more whole MIDI track events), returning just that take's bytes with redundant
status bytes omitted. Each event starts with delta ticks: shortest big-endian
base-128 VLQ, continuation bit 128, 1..4 bytes. Then:
* 9c key velocity (hex status, channel c=0..15): start a voice; velocity 0
  means release. 8c key velocity releases regardless of velocity. Release the
  oldest still-down voice on that channel/key; unmatched release is illegal.
* Bc 64 value (controller decimal 64): sustain on that channel iff value>=64.
  Released voices sound until pedal off if sustained; retrigger never cuts them.
* FF 51 03 then positive 3-byte big-endian tempo. No other events supported.
Channel data bytes are 0..127. Channel status may be omitted iff same as last
(including across takes); tempo clears running status. Don't rewrite releases.

clock() -> (elapsed,tempo,status byte or None). Start (0,500000,None), pedals
up. Elapsed in 1/480 microseconds: add delta times PRE-event tempo exactly.
voices(channel,key) -> (down count, sum of sounding velocities, earliest still
sounding start elapsed or None); query inputs valid. undo() rolls back one
successful play. Malformed input, illegal events or empty history on undo:
ValueError, no effects, even on running status. Support 100k events/calls in
near-linear time and space plus voices silenced, including long held chords.""",
    {
        "piano.py": r"""class Tape:
    def __init__(self):
        self.keys = {}
        self.time = 0
        self.history = []
    def play(self,data):
        self.history.append(self.keys.copy())
        for i in range(0,len(data),4):
            dt,s,k,v = data[i:i+4]
            self.time += dt*500000
            self.keys[s%16,k] = (1,v,self.time)
        return data
    def voices(self,c,k): return self.keys.get((c,k),(0,0,None))
    def clock(self): return self.time,500000,None
    def undo(self): self.keys = self.history.pop()
""",
    },
    _CHECK
    + r"""from piano import Tape
r = Random(21890)
def vlq(x): return vlq(x>>7)[:-1]+bytes([128+(x>>7)%128,x%128]) if x>=128 else bytes([x])
g = Tape()
tempo,now,s,notes,pedal,hist = 500000,0,None,[],set(),[]
keys = [(c,k) for c in (0,4,15) for k in (0,60,127)]
reject(g.undo); reject(g.play,b'\0\0\1')
for i in range(4200):
    if hist and r.random()<.42:
        g.undo(); tempo,now,s,notes,pedal = hist.pop()
    else:
        hist.append((tempo,now,s,notes[:],pedal.copy()))
        data = canon = b''
        for _ in range(r.randrange(8)):
            dt = r.choice([0,127,128,16384,268435455,r.randrange(5000)])
            now += tempo*dt
            data += vlq(dt); canon += vlq(dt)
            c,k = key = r.choice(keys)
            down = [j for j,(p,v,t,d) in enumerate(notes) if p==key and d]
            action = r.randrange(12)
            if not action:
                tempo,s = r.choice([1,0xffffff,r.randrange(1,999999)]),None
                raw = b'\xffQ\3'+tempo.to_bytes(3,'big')
                data += raw; canon += raw; continue
            if action<=2:
                op,k,v = 176+c,64,r.choice([0,63,64,127])
                if v>=64: pedal.add(c)
                else:
                    pedal.discard(c)
                    notes = [a for a in notes if a[3] or a[0][0]!=c]
            elif down and action<=9:
                op,v = r.choice([(128+c,r.randrange(128)),(144+c,0)])
                j = down[0]
                if c in pedal: notes[j] = (*notes[j][:3],False)
                else: notes.pop(j)
            else:
                op,v = 144+c,r.randrange(1,128)
                notes.append((key,v,now,True))
            data += bytes([op]*(op!=s or r.randrange(2))+[k,v])
            canon += bytes([op]*(op!=s)+[k,v]); s = op
        if i%6==0:
            for bad in ('00 81 01 01','80 00 90 00 01','81 81 81 81 00 90 00 01','00 b1 41 00',
                        '00 ff 51 03 00 00 00','00 ff 51 03 01 02 03 00 01 02','00 90 03 ff','00 90 00'):
                reject(g.play,data+bytes.fromhex(bad))
        assert g.play(data)==canon
    assert g.clock()==(now,tempo,s)
    for key in keys:
        group = [a for a in notes if a[0]==key]
        assert g.voices(*key)==(sum(a[3] for a in group),sum(a[1] for a in group),group[0][2] if group else None)

g = Tape()
n = 24000
for i in range(n):
    g.play(b'\1\x90\0\2')
    assert g.voices(0,0)==(i+1,2*i+2,500000)
for i in range(n):
    g.play(b'\0\0\0')
    remaining = n-i-1
    assert g.voices(0,0)==(remaining,2*remaining,(i+2)*500000 if remaining else None)
""",
)

TASKS["coil_yard"] = (
    """Repair Yard() in coils.py. Each lane A..Z is initially empty. post(s)
executes one or more commands separated by ';', returning a tuple of costs
(integer cents) for just the S commands in order. Exact syntax (one space):
 B a n price   append a coil of n metres to lane a at TOTAL price
 M a b n       remove first n metres of a and append in order to b (may equal a)
 S a n         sell and remove first n metres of a
 R a           reverse lane a end to end, including metres within each coil
Lane arguments are single uppercase ASCII letters. n positive decimal; price
nonnegative decimal with mandatory point and two fractional digits. ASCII,
no signs or leading zeros except a single integer zero. Each coil's original
first k metres cost round-to-nearest-even(k * total cents / original length).
This defines individual metre costs permanently, even after cutting and turning.
front(a,n) quotes the first n metres in cents without changing anything (n a
positive int, a a valid lane). undo()/redo() step backward/forward one post;
a new success including a no-op clears redo. Raise ValueError on unavailable
history, bad syntax or insufficient length at any step. Errors leave all state
including undo and redo unchanged. Support 100k commands/steps, n and total
cents up to 10**18 per command. Need polylog work per command/query, even
turning whole lanes and moving long runs of fragments. No float rounding.""",
    {
        "coils.py": r"""class Yard:
    def __init__(self):
        self.stock = {chr(i):[] for i in range(65,91)}
        self.saved = []
    def front(self,a,n): return sum(self.stock[a][:n])
    def post(self,s):
        self.saved.append(self.stock.copy())
        costs = []
        for row in s.split(';'):
            op,a,*args = row.split()
            if op=='B':
                n = int(args[0])
                self.stock[a].extend([round(float(args[1])*100/n)]*n)
            elif op=='R': self.stock[a].reverse()
            else:
                n = int(args[-1])
                if op=='S': costs.append(self.front(a,n))
                else: self.stock[args[0]].extend(self.stock[a][:n])
                del self.stock[a][:n]
        return tuple(costs)
    def undo(self): self.stock = self.saved.pop()
    def redo(self): raise ValueError
""",
    },
    _CHECK
    + r"""from coils import Yard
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
""",
)
