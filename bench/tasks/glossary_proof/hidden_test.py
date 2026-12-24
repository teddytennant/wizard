from glossary import proof
from random import Random
from heapq import heappush, heappop
r = Random(42453)
for _ in range(300):
    # Construct token spans before rendering arbitrary punctuation.
    words = r.choices(['ß','SS','Σ','ς','İ','i','i_','ﬃ','FFI','五','a²','²'],k=r.randrange(40))
    text, spans, rules, expected = '', [], [], []
    for w in words:
        text += r.choice(['.','\n ','\u0301','-','🙂'])
        spans.append((len(text),len(text)+len(w)))
        text += w
    folded = list(map(str.casefold,words))
    groups = [[] for w in words]
    for j in range(50 if words else 0):
        i = r.randrange(len(words))
        chunk = words[i:i+r.randint(1,5)]
        phrase = '/'+' + '.join(chunk)+'!'
        if j%2: phrase = phrase.upper()
        a,b = spans[i][0], spans[i+len(chunk)-1][1]
        lo,hi = r.choice([(a,b),(a+1,b),(a,b-1),(0,len(text))])
        p = r.randrange(-2,3)
        rules.append((phrase,lo,hi,p))
        key = [x.casefold() for x in phrase.strip('/!').split(' + ')]
        for k,(s,_) in enumerate(spans):
            if s >= lo and folded[k:k+len(key)] == key:
                e = spans[k+len(key)-1][1]
                if e <= hi: groups[k].append((len(key),p,-j,e))
    for (s,_),g in zip(spans,groups):
        if g:
            _,_,neg,e = max(g)
            expected.append((s,e,-neg,len(g)))
    copy = rules[:]
    assert proof(text,copy)==expected and copy==rules

# Hundreds of millions of hits collapse to intervals of token indices.
n = 200000
text = 'ſ S '*100000
rules, events, heap, expected = [], [], [], []
for j in range(50000):
    size = j+1 if j<1350 else r.randint(1,12)
    a,b,p = r.randrange(n//3),n-r.randrange(n//3),r.randrange(-7,7)
    rules.append(('s '*size,2*a,2*b-1,p))
    events.append((a,-size,-p,j,b-size))
events.sort(reverse=True)
ends = sorted(item[-1] for item in events)
expired = 0
for i in range(n):
    while events and events[-1][0]<=i: heappush(heap,events.pop()[1:])
    while expired<len(ends) and ends[expired]<i: expired += 1
    while heap and heap[0][-1]<i: heappop(heap)
    if heap:
        length,_,j,_ = heap[0]
        expected.append((2*i,2*(i-length)-1,j,len(rules)-len(events)-expired))
assert proof(text,rules) == expected
assert proof(text,[('s '*80000+'z',0,len(text),0)]) == []
open("_passed", "w").close()
