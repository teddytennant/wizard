from scan import Scan

pairs = [(b'\r\n',('',)), ('é,🙂,"x\r\n""",\n'.encode(), ('é','🙂','x\r\n"','')),
         (b',"",a\r\n', ('','','a')), (b'"\r"\n', ('\r',)), (b'\n',('',))]
for last,fields in [(b'',()),(b'x,',('x','')), (b'"a"""', ('a"',)), (b'""',('',))]:
    wire, expected = b'', []
    for raw,row in pairs*3 + ([(last,fields)] if last else []):
        wire += raw
        expected.append((len(wire),row))
    for step in (1,2,7,19,1024):
        pos, done, sent, reads, err = 0, 0, set(), set(), ValueError('pause')
        def read():
            global pos
            assert pos <= len(wire) and len(reads)+len(sent) == attempt
            if done < len(expected): assert expected[done][0] > pos or last and done == len(expected)-1
            if pos not in reads:
                reads.add(pos); raise err
            chunk = wire[pos:pos+step]
            pos += len(chunk) or 1
            return chunk
        def send(ticket,*args):
            global done
            assert ticket == attempt == len(reads)+len(sent) and args == expected[done] and args[0] <= pos
            if done not in sent:
                sent.add(done); raise err
            done += 1
        s = Scan(read)
        for attempt in range(1000):
            try: assert s.pump(lambda *a,t=attempt: send(t,*a)) is None
            except ValueError as e: assert e is err
            else: break
        assert pos == len(wire)+1 and done == len(expected) and s.pump(send) is None
for bad in (b'"a" ', b'x"', b'"a""', b'\r', b'\rx', b'x,\xff', b'"\xc3"', b'"x"y\nvalid\n'):
    chunks = iter(['λ\r\n'.encode()+bad[:1],bad[1:],b''])
    out, s = [], Scan(lambda: next(chunks))
    for _ in range(2):
        try: s.pump(lambda *a: out.append(a))
        except ValueError as e: assert e.args == (4,); chunks = iter(())
        else: raise AssertionError(bad)
    assert out == [(4,('λ',))]
from itertools import chain, repeat
out = []
Scan(chain(repeat(b'a',600000), [b'']).__next__).pump(lambda *a: out.append(a))
assert out == [(600000,('a'*600000,))]
open("_passed", "w").close()
