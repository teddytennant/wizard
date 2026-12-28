from collections import Counter
from itertools import product
from random import Random
from depot import Depot

def one(*xs): return 'one', xs
def all_of(*xs): return 'all', xs
def part(k, n=1, c=0): return 'part', k, n, c
empty = all_of()

# Expand small trees without considering stock. Keep raw leaves until
# testing a complete selection against all other current receipts.
def expand(tree):
    kind = tree[0]
    if kind == 'part': yield (), [tree[1:]]
    elif kind == 'one':
        for i, child in enumerate(tree[1]):
            for path, leaves in expand(child): yield (i,*path), leaves
    else:
        for combo in product(*(expand(t) for t in tree[1])):
            yield sum((p for p,_ in combo),()), sum((l for _,l in combo),[])

stock = {'a':4,'β':2,'':3,'bad':0}
orders = ('', 'bench', 'other', 'R')
source = stock.copy()
d = Depot(source)
source['a'] = 0
history = {o:[] for o in orders}

def latest(o): return history[o][-1][1] if history[o] else (0,0,(),())

def available(ignore=None):
    left = Counter(stock)
    for o in orders:
        if o != ignore: left.subtract(dict(latest(o)[3]))
    return dict(left)

def check():
    for o in orders: assert d.current(o) == latest(o), o
    f = d.free()
    assert isinstance(f,dict) and f == available()
    f.clear()
    assert d.free() == available()

def ask(o, version, tree):
    rows = history[o]
    want = None
    if version < len(rows):
        old, result = rows[version]
        if old == tree: want = result
    elif version == len(rows):
        plans = []
        for path, leaves in expand(tree):
            used = Counter()
            for k,n,c in leaves: used[k] += n
            if all(available(o)[k] >= n for k,n in used.items()):
                plans.append((sum(c for _,_,c in leaves),path,tuple(sorted(used.items()))))
        if plans:
            want = (version+1, *min(plans))
            rows.append((tree,want))
    try: got = d.replace(o,version,tree)
    except ValueError: assert want is None, (o,version,tree,want)
    else: assert want is not None and got == want, (o,version,tree,got,want)
    check()

class Cancel(BaseException): pass

def scope(body, error=None):
    lengths = {o:len(h) for o,h in history.items()}
    try:
        with d.draft():
            body()
            check()
            if error is not None: raise error
    except BaseException as exc:
        assert exc is error
        for o,h in history.items(): del h[lengths[o]:]
    else: assert error is None
    check()

check()
a, b, c = part('a',2),part('β'),part('',2)
first = all_of(one(a,one(b,c)), one(a,b), a, part('a'))
ask('',0,first)
ask('',1,all_of(a,a,b,b,c,part('bad')))
ask('',1,one(all_of(a,a,part('bad')),all_of(a,a,c)))
ask('',0,all_of(*first[1])); ask('',0,empty)
ask('bench',0,one(c,part('bad')))

def inner():
    ask('',2,empty)
    ask('bench',0,c)
    ask('',3,one(a,part('β',2,-11)))
    ask('',0,first)

def outer():
    scope(inner, ValueError('discard'))
    scope(inner)
    ask('',3,empty)
    ask('other',0,all_of(a,one(b,empty)))

scope(outer,Cancel())
ask('',2,one(part('a',3,-2),part('β',1,-3)))
ask('bench',0,all_of(c,part('')))
ask('bench',1,empty); ask('bench',2,empty)
ask('bench',0,c)

r = Random(973)
def tree(depth):
    if not depth or r.randrange(3)==0:
        return part(r.choice(list(stock)), r.randint(1,3), r.randint(-3,3))
    fn = r.choice([one, all_of])
    return fn(*(tree(depth-1) for _ in range(r.randint(int(fn==one),3))))

def exercise(depth):
    for _ in range(6):
        if depth and r.randrange(4)==0:
            scope(lambda: exercise(depth-1),r.choice([None,Cancel(),RuntimeError()]))
        else:
            o = r.choice(orders)
            v = len(history[o])
            if v and not r.randrange(4):
                i = r.randrange(v)
                ask(o,i,history[o][i][0] if r.randrange(2) else tree(2))
            else: ask(o,v+(r.randrange(12)==0),tree(3))
for _ in range(30): exercise(3)

# Closed-form optimum: defer all expensive substitutions until the end.
d = Depot({'p':35,'q':35})
slot = one(part('p',1,-4),part('q',1,3))
wide = all_of(*([slot]*70))
answer = 1,-35,(0,)*35+(1,)*35,(('p',35),('q',35))
assert d.replace('wide',0,wide) == answer
try: d.replace('wide',1,all_of(*([slot]*71)))
except ValueError: pass
else: raise AssertionError('overcommitted')
assert d.free() == {'p':0,'q':0} and d.current('wide') == answer
assert d.replace('wide',1,empty) == (2,0,(),())
assert d.replace('wide',0,wide) == answer and d.free() == {'p':35,'q':35}
open("_passed", "w").close()
