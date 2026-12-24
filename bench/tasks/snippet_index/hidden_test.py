import sys
from random import Random

if hasattr(sys, 'monitoring'):
    monitor = sys.monitoring
    monitor.use_tool_id(3, 'work budget')
    def measure(tick, fn, args):
        monitor.register_callback(3, monitor.events.INSTRUCTION, tick)
        monitor.set_events(3, monitor.events.INSTRUCTION)
        try:
            return fn(*args)
        finally:
            monitor.set_events(3, 0)
else:
    def measure(tick, fn, args):
        def trace(frame, event, arg):
            if event == 'call':
                frame.f_trace_lines = False
                frame.f_trace_opcodes = True
            elif event == 'opcode':
                tick(None, None)
            return trace
        sys.settrace(trace)
        try:
            return fn(*args)
        finally:
            sys.settrace(None)

def bounded(limit, fn, *args):
    left = limit
    def tick(code, offset):
        if code is measure.__code__:
            return
        nonlocal left
        left -= 1
        if left == -1:
            raise AssertionError((fn.__name__, 'exceeded Python instruction budget', limit))
    result = measure(tick, fn, args)
    assert left >= 0
    return result

from itertools import combinations
from snippets import Search

r = Random(52371)
s = Search()
docs = {}

def check(pattern, slack):
    out = []
    for doc, words in docs.items():
        spans = []
        for seq in combinations(range(len(words)), len(pattern)):
            size = seq[-1] + 1 - seq[0]
            if size <= len(pattern)+slack and all(
                    x is None or x == words[i] for x, i in zip(pattern, seq)):
                spans.append((size, seq[0]))
        if spans:
            size, a = min(spans)
            out.append((doc, a, a+size))
    out.sort(key=lambda row: (row[2]-row[1], row[0]))
    result = s.find(pattern, slack)
    assert result == out, (pattern, slack, result, out)

def change(doc, words):
    if words is None:
        assert s.drop(doc) is None
        docs.pop(doc, None)
    else:
        docs[doc] = tuple(words)
        assert s.put(doc, iter(words) if doc % 2 else words) is None
        words.clear()

for i, text in enumerate(['ababa', 'abbacba', 'aaabaaaa', 'xaba', '']):
    change(i-2, list(text))
for bad in (0, 77):
    boom = OSError()
    def broken():
        yield from 'bbbab'
        raise boom
    try: s.put(bad, broken())
    except OSError as e: assert e is boom
    else: assert False
    for pat in [('b',), ('a', 'b', 'a'), (None, 'b', None), ('a', None, None, 'a')]:
        for gap in (0, 1, 50): check(pat, gap)

alphabet = ['', 'A', 'a', 'b', 'a', 'b', 'ß']
for step in range(450):
    i = r.randrange(-4, 7)
    change(i, r.choices(alphabet, k=r.randrange(10)) if r.randrange(5) else None)
    for _ in range(4):
        pat = r.choices(alphabet + [None]*3, k=r.randint(1, 6))
        pat[r.randrange(len(pat))] = r.choice(alphabet)
        check(tuple(pat), r.choice([0, 1, 2, 10**10]))

s = Search()
n = 12000
for i in range(n):
    words = ('a', 'b', 'b', 'a', str(i))
    if i in (2048, 8192): assert bounded(16000, s.put, i, words) is None
    else: s.put(i, words)
# x,y,z have the same document frequency. Only y has few occurrences.
s.put(-1, iter('x'*n + 'y' + 'z'*n + 'xxxyzz'))

def probe(text, want, slack=10**10):
    pat = tuple(None if t == '?' else t for t in text)
    assert bounded(16000, s.find, pat, slack) == want, text

probe('xxyzz', [(-1, n-2, n+3)])
probe('y?y', [(-1, n, 2*n+5)])
probe('xy?z?', [(-1, n-1, n+4)], 0)
probe('abqa', [])
probe('ab?q', [])
for i in [n-1, 0, n//2]:
    assert bounded(16000, s.put, i, iter('abqba')) is None
probe('abqba', [(i, 0, 5) for i in (0, n//2, n-1)])
assert bounded(16000, s.drop, 0) is None
assert bounded(16000, s.put, n//2, iter('aabbb')) is None
probe('a?q?a', [(n-1, 0, 5)])
probe('abqa', [], 0)
probe('abqa', [(n-1, 0, 5)], 1)

# Common terms on either side of a large hole, with no tight local match.
s.put(-3, iter('ab'*n + 'c'*n + 'q' + 'c'*n + 'ab'*n))
probe('abqba', [(n-1, 0, 5), (-3, 2*n-2, 4*n+4)])
probe('abqba', [(n-1, 0, 5)], 2*n)
assert bounded(16000, s.drop, n-1) is None
probe('bqa', [(-3, 2*n-1, 4*n+2)])
open("_passed", "w").close()
