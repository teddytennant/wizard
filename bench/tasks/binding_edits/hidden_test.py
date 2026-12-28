import random
from syntax import bindings
from rename import rename

def reject(fn, *args):
    try: fn(*args)
    except ValueError: return
    raise AssertionError(args)

for bad in ['let a=x; {', '}', ';', 'let = a;', 'let x=;', 'let x=x',
            'let a a;', 'let a=b;;', 'x y;', 'x.let;', 'let let=a;', 'x.();',
            'f(,x);', 'f(x,);', '(x,y);', 'a(b;', 'a(b));', '();', 'a/;','a/*/',
            '/* /* */', 'x; */', 'a.9x;', 'f(é);', 'x\v;', '"abc', '"a\\";',
            'let x = f({x;});', 'a/*foo*/b;', 'a = b;', 'b();let x =x; x..a;']:
    reject(bindings, bad)
    reject(rename, bad, {})
for good in ['', ' //}', '{} /*"*/', '"".x("");', '/* /* a */ // */']:
    assert bindings(good) == {} and rename(good,{}) == good

# Build source from labelled spans, independently of tokenization.
# A declaration is published by the following ! marker (the semicolon).
template = r"""/* π /* let x = x; */ } */
let/**/|+x| = |-x|.x("猫\" //", |-free|)|!|
let |+y| = (|-x|)(|-x|.y, "/*
}")|!| //🐈 x
|{|let |+x| = |-y|.x(|-x|)|!| |-x| . /* y */ y (|-y|);
|{|let |+z| = |-x||!| |-free|(|-z|, |-y|);|}|
let |+x| = |-x||!| |-x|(|-y|);|}|
|-x|(|-y|);|{|let |+z| = |-let2||!| |-z|.z();|}| //end""".replace('\n','\r\n').split('|')

def render(changes):
    scope, owners, pos, chunks, table = [{}], [], 0, [], {}
    starts = []
    for part in template:
        if part in ('{','}'):
            if part == '{': scope.append(scope[-1].copy())
            else: scope.pop()
        elif part == '!':
            scope[-1][name] = decl
            part = ';'
        elif part.startswith(('+','-')):
            owner = original[len(owners)] if changes else None
            word = changes.get(owner, part[1:])
            if part[0] == '+':
                decl, name = len(owners), word
                dest = decl
            else: dest = scope[-1].get(word)
            owners.append(dest)
            starts.append(pos)
            table[pos] = None if dest is None else starts[dest]
            part = word
        chunks.append(part)
        pos += len(part.encode())
    return ''.join(chunks), table, owners

text, expected, original = render({})
assert bindings(text) == expected
positions = list(expected)
for p in range(len(text.encode())+1):
    if expected.get(p) is None: reject(rename,text,{p:'new'})
for name in ['', 'x.y','9','let','x ','π','\na','x\n']:
    reject(rename,text,{positions[0]:name})
refs = [positions[i] for i,x in enumerate(original) if x == 0]
reject(rename,text,{refs[0]:'v', refs[-1]:'w'})

r = random.Random(125)
ids = sorted(set(original)-{None})
plans = [{ids[0]:'y', ids[1]:'x', ids[2]:'y', ids[4]:'y'}, dict.fromkeys(ids,'_')]
for _ in range(200):
    plans.append({i:r.choice(['x','y','z','let2','free','_X9','v'+str(i)])
                  for i in r.sample(ids,r.randint(1,len(ids)))})
for plan in plans:
    edits = {}
    for i,word in plan.items():
        choices = [p for p,t in expected.items() if t == positions[i]]
        for p in r.sample(choices,r.randint(1,len(choices))): edits[p] = word
    new, table, owners = render(plan)
    if owners != original: reject(rename,text,edits)
    else:
        assert rename(text,edits) == new
        assert bindings(new) == table
open("_passed", "w").close()
