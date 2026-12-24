from random import Random
def reject(fn, *args):
    try: fn(*args)
    except ValueError: return
    raise AssertionError(('accepted',args))
from piano import Tape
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
open("_passed", "w").close()
