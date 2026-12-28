import random
from outbox import Outbox

r = random.Random(913)
q = Outbox()
# Event ledger: only commits erase pushes. Tickets refer to immutable sequence ranges.
log, held = {}, {}
serial = 0

def push():
    global serial
    serial += 1
    k = r.choice('abcdea')
    patch = {f:r.choice([None, '', str(serial)]) for f in 'xyz' if r.randrange(2)}
    reset = not r.randrange(4)
    log[serial] = k,reset,patch
    tmp = patch.copy()
    assert q.push(k,tmp,reset) == serial
    tmp['late'] = 'mutation'

def batch(k): return [i for i in log if log[i][0] == k]

def row(k):
    ids = batch(k)
    start = max((i for i in ids if log[i][1]), default=0)
    patch = {}
    for i in reversed(ids):
        if i < start: break
        for f,v in log[i][2].items(): patch.setdefault(f,v)
    if start: patch = {f:v for f,v in patch.items() if v is not None}
    return ids[0],k,bool(start),patch

for turn in range(260):
    noisy = turn < 245
    if noisy:
        for _ in range(r.randrange(5)): push()
    limit = r.randint(1,6)
    keys = list(dict.fromkeys(k for k,_,_ in log.values()))[:limit]
    groups = {k:batch(k) for k in keys if k not in held}
    expected = tuple(row(k) for k in groups)
    calls, ended = [], []
    error = RuntimeError(turn)

    def replies(pairs, unknown):
        r.shuffle(pairs)
        if noisy: push()
        for ident, apply in pairs:
            if noisy and r.randrange(4) == 0: continue
            yield ident, apply()
            if noisy and r.randrange(3) == 0: push()
            if noisy and r.randrange(8) == 0:
                ended.append(ValueError)
                yield ident, 'duplicate' if type(ident) == int else True
                raise AssertionError('overread')
        if noisy and r.randrange(7) == 0:
            ended.append(error)
            raise error
        if noisy and r.randrange(6) == 0:
            ended.append(ValueError)
            yield unknown, 'bad' if type(unknown) == int else False
            raise AssertionError('overread')
        ended.append(None)

    def prepare(rows):
        assert rows == expected and rows and not calls
        calls.append('p')
        def pin(k):
            ticket = f'{turn}:{k}'
            held[k] = ticket,groups[k]
            return ticket
        return replies([(ids[0], lambda k=k:pin(k)) for k,ids in groups.items()], -1)

    def tickets(): return tuple(held[k][0] for k in keys if k in held)

    def finish(ts):
        assert ts == tickets() and ts and calls == (['p'] if expected else [])
        assert not expected or ended == [None]
        calls.append('f')
        def settle(k):
            _,ids = held.pop(k)
            if noisy and r.randrange(3) == 0: return False
            for i in ids: del log[i]
            return True
        return replies([(held[k][0], lambda k=k:settle(k)) for k in keys if k in held], '?')

    try: assert q.send(limit,prepare,finish) is None
    except (ValueError, RuntimeError) as exc:
        assert ended and (ended[-1] is exc or ended[-1] is type(exc))
    else:
        assert len(ended) == len(calls) and not any(ended)
        assert ('p' in calls) == bool(expected) and ('f' in calls or not tickets())
assert not log and not held
open("_passed", "w").close()
