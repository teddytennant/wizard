import json, sqlite3
from random import Random
from booking import exchange

# A timeline of successful manifests is the entire model. Rebuild every
# revision from distinct consecutive holdings, never by querying SQL.
seats = ('A','B','C','D','',"O'Brien",'ö','a\0z')
parties = ('', 'g', 'G', 'x,1', '旅', 'q\0b')

def wire(x): return json.dumps(x, separators=(',',':'), sort_keys=True)

def state():
    series = {p:[set()] for p in parties}
    tickets = {}
    for token, rows in timeline:
        for p, _, s in rows:
            if series[p][-1] != set(s): series[p].append(set(s))
        tickets[token] = (wire(rows), wire({p:len(series[p])-1 for p,_,_ in rows}))
    return series, tickets

def check():
    series, tickets = state()
    assert db.in_transaction == outer
    assert set(db.execute('select * from seats')) == {(s,) for s in seats}
    assert set(db.execute('select * from parties')) == {(p,len(h)-1) for p,h in series.items() if len(h)>1}
    assert set(db.execute('select * from claims')) == {(s,p) for p,h in series.items() for s in h[-1]}
    assert set(db.execute('select * from receipts')) == {(k,*v) for k,v in tickets.items()}
    assert list(db.execute('select * from scratch')) == ([(1,)] if outer else [])
    assert not list(db.execute('select * from pending'))

def request(token, rows, fault=None):
    series, tickets = state()
    canonical = sorted((p,v,sorted(s)) for p,v,s in rows)
    expected = None
    if token in tickets:
        old, answer = tickets[token]
        if old == wire(canonical): expected = json.loads(answer)
    else:
        updates = {p:set(s) for p,_,s in rows}
        occupied = [s for p,h in series.items() for s in updates.get(p,h[-1])]
        if (len(updates) == len(rows) and len(set(occupied)) == len(occupied)
            and set(occupied) <= set(seats)
            and all(len(s)==len(set(s)) and len(series[p])==v+1 for p,v,s in rows)):
            expected = {p:v+(set(s)!=series[p][-1]) for p,v,s in rows}
    boom = LookupError(token)
    def produce():
        for row in rows:
            yield row
            check()
        if fault == 'producer': raise boom
    try: result = exchange(db, token, produce())
    except LookupError as e: assert fault == 'producer' and e is boom
    except sqlite3.IntegrityError as e:
        assert fault in ('stop','defer') and expected is not None
        assert ('blocked' if fault=='stop' else 'FOREIGN KEY') in str(e)
    except ValueError: assert expected is None and not fault, (token,rows,expected)
    else:
        assert isinstance(result, dict)
        assert not fault and expected is not None and result == expected, (token,rows,result,expected)
        result.clear()
        if token not in tickets: timeline.append((token,canonical))
    check()

r = Random(513)
for options in ({}, {'isolation_level':None}):
    db = sqlite3.connect(':memory:', **options)
    timeline, outer = [], False
    db.executescript("""
        pragma foreign_keys=on;
        create table seats(seat text primary key);
        create table parties(party text primary key, rev integer not null);
        create table claims(seat text primary key references seats, party text references parties);
        create table receipts(token text primary key, body text not null, answer text not null);
        create table scratch(n integer);
        create table pending(s text references seats deferrable initially deferred);
        create trigger stop after insert on receipts when new.token='stop' and exists(select 1 from scratch)
        begin select raise(abort,'blocked'); end;
        create trigger defer after insert on receipts when new.token='defer'
        begin insert into pending values ('missing'); end;
    """)
    db.executemany('insert into seats values (?)', [(s,) for s in seats]); db.commit()
    first = [('g',0,('A','B')), ('',0,('C',)), ('旅',0,())]
    swap = [('',1,('B','A')), ('g',1,('C',))]
    request('defer',first,'defer')
    request('α\0',first)
    request('α\0',first,'producer')
    request('α\0',first[:-1])
    request('bad',first+first,'producer')
    for rows in ([('旅',0,('A',))], [('g',1,('A','A'))], [('',1,('Z',))],
                 [('',1,()),('',1,())], [('g',1,('C',)),('',1,('C',))], swap[:1]+[('g',0,())]):
        request('retry',rows)
    db.execute('begin'); db.execute('insert into scratch values (1)'); outer = True
    db.execute('savepoint exchange'); cut = len(timeline)
    request('stop',swap,'stop')
    request('retry',swap,'producer')
    request('retry',[('g',1,()),('旅',0,('C',))])
    request('retry',swap)
    request('α\0', [('旅',0,()), ('',0,('C',)), ('g',0,('B','A'))])
    db.execute('rollback to exchange'); del timeline[cut:]; check()
    request('retry',[('g',1,())]); db.execute('release exchange')
    db.rollback(); outer = False; del timeline[cut:]; check()
    request('stop',swap)
    request('retry',[('g',2,()),('',2,('A','B'))])
    request('noop',[('g',3,()),('',2,('B','A')),('q\0b',0,())])
    request('new',[('q\0b',0,('a\0z',))])
    request('noop',[('q\0b',0,()),('',2,('A','B')),('g',3,())])
    request('',[]); request('',[])
    # Reopen the same saved database without any Python-side cache.
    clone = sqlite3.connect(':memory:', **options)
    db.backup(clone); db.close(); db = clone
    db.execute('pragma foreign_keys=on')
    request('α\0',first)
    request('retry',[('g',2,()),('',2,('A','B'))])
    for i in range(100):
        series,_ = state()
        chosen = r.sample(parties,r.randint(1,5))
        free = [s for s in seats if not any(s in series[p][-1] for p in parties if p not in chosen)]
        allocation = {p:[] for p in chosen}
        for s in free:
            if r.randrange(3): allocation[r.choice(chosen)].append(s)
        rows = [(p,len(series[p])-1,tuple(ss)) for p,ss in allocation.items()]
        if i%6 == 0: rows.append((chosen[-1],0,()))
        request(str(i//2) if i%5==0 else str(i),rows)
        k, batch = r.choice(timeline)
        request(k,[(p,v,tuple(reversed(ss))) for p,v,ss in reversed(batch)])
    db.close()
open("_passed", "w").close()
