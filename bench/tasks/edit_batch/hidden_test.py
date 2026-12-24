from coords import Index
from refactor import apply
from random import Random
import re


def invalid(fn, *args):
    try:
        fn(*args)
    except ValueError:
        return
    raise AssertionError(args)


def table(s, enc):
    # Small-case oracle: tokenize whole breaks and measure encoded prefixes.
    fmt, unit = {'utf-8': ('utf8', 1), 'utf-16': ('utf-16-le', 2),
                 'utf-32': ('utf-32-be', 4)}[enc]
    pos = {0: (0, 0)}
    line = base = 0
    for match in re.finditer(r'\r\n|.', s, re.S):
        i = match.end()
        if match[0] in ('\r', '\n', '\r\n'):
            line += 1
            base = i
        pos[i] = line, len(s[base:i].encode(fmt)) // unit
    return pos


encodings = ['utf-16', 'utf-8', 'utf-32']
for enc in encodings:
    for text in ['', '\n', '\r\n\r', 'a\u2028\x85\v\f\n\0\r猫é🪶a\u0301\r\n\r\n']:
        t = table(text, enc)
        idx = Index(text, enc)
        for i in range(-1, len(text) + 2):
            if i in t:
                assert idx.position(i) == t[i] and idx.offset(t[i]) == i
            else:
                invalid(idx.position, i)
        for line in range(-1, t[len(text)][0] + 2):
            for col in range(-1, 24):
                if (line, col) not in t.values():
                    invalid(idx.offset, (line, col))
invalid(Index, '', 'latin1')
invalid(apply, '', [], [], 'utf8')
p = [(0, i) for i in range(7)]
for edits in [[(2,1)], [(1,3),(0,2)], [(2,2),(1,4)], [(1,4),(1,2)],
              [(0,1),(1,1),(0,1)], [(2,6)], [(1,2),(3,3),(0,5)]]:
    invalid(apply, 'abcde', iter((p[a], p[b], '') for a,b in edits), [])
invalid(apply, '🪶', [(p[1], p[2], 'a')], [])
invalid(apply, 'a\r\nb', [], [(p[2], 'right')])
invalid(apply, '', [], [(p[0], 'center')])


def check(s, ops, enc):
    # Model each original boundary, keeping a correspondence through unchanged
    # gaps. Adjacent groups need a separator character untouched even by repair.
    src = table(s, enc)
    dst = ''
    before, after, spans = {}, {}, []
    skip = 0
    for i in sorted(src):
        if i < skip:
            before[i], after[i] = before[owner], after[owner]
            continue
        before[i] = len(dst)
        batch = sorted((x for x in ops if x[0] == i), key=lambda x:x[1])
        if batch:
            owner, skip = i, batch[-1][1]
            dst += ''.join(v for _, _, v in batch)
            spans.append((i, skip, before[i], len(dst)))
        after[i] = len(dst)
        if i >= skip and i < len(s):
            dst += s[i:min(j for j in src if j > i)]
    out = table(dst, enc)
    marks, expected = [], []
    for i in reversed(src):
        for g, j, delta in [('left', before[i], -1), ('right', after[i], 1)]:
            marks.append((src[i], g))
            expected.append((out[j if j in out else j + delta], g))
    # Delimit undo groups by the gaps remaining after removing bisected CRLF ends.
    undo = []
    if spans:
        a, _, u, _ = spans[0]
        for n, (_, b, _, v) in enumerate(spans):
            if n + 1 < len(spans):
                c, _, w, _ = spans[n+1]
                if w-v <= (v not in out) + (w not in out):
                    continue
            l, r = int(u not in out), int(v not in out)
            undo.append((out[u-l], out[v+r], s[a-l:b+r]))
            if n + 1 < len(spans):
                a, u = c, w
    edits = [(src[a], src[b], v) for a,b,v in ops]
    got = apply(s, iter(edits), iter(marks), enc)
    assert got == (dst, expected, undo), (s, ops, enc, got, dst, expected, undo)
    assert apply(dst, iter(undo), [], enc)[0] == s


r = Random(870)
chars = 'a\r\n🪶\r\n\0猫\u0301\u2029'
for enc in encodings:
    check('a\rX\nb', [(2,3,'')], enc)
    check('ABC', [(1,2,'\n'), (0,1,'\r'), (1,1,''), (2,2,'')], enc)
    check('a\rXb', [(0,1,''), (2,3,'\n')], enc)
    check('abc', [(0,1,'a'), (1,3,'D'), (1,1,'z'), (1,1,'A'), (3,3,'!')], enc)
    for _ in range(260):
        s = ''.join(r.choices(chars, k=r.randrange(26)))
        points = list(table(s, enc))
        ops = []
        for _ in range(r.randrange(17)):
            a = r.choice(points)
            b = a if r.randrange(2) else r.choice([p for p in points if p >= a])
            if any(a < y and b > x for x,y,_ in ops):
                continue
            ops.append((a, b, ''.join(r.choices(chars, k=r.randrange(5)))))
        check(s, ops, enc)

n = 30000
q = lambda i: (0, i)
edits = [(q(5*i+2), q(5*i+3), 'b🪶') for i in reversed(range(n))]
marks = [(q(5*i+2), 'right') for i in range(n)]
new, moved, undo = apply('🪶aaa'*n, edits, marks)
assert new == '🪶b🪶aa'*n and moved == [(q(7*i+5), 'right') for i in range(n)]
assert undo == [(q(7*i+2), q(7*i+5), 'a') for i in range(n)]
assert edits[0][0] == q(5*n-3) and marks[0] == (q(2),'right')
open("_passed", "w").close()
