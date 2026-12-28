def batch(gap, events):
    rows = {}
    for i,r,t,v in events: rows[i] = (t,v)
    out = []
    for t,v in sorted(p for p in rows.values() if p[0] is not None):
        if out and t-out[-1][1] < gap:
            a,_,n,s,h = out.pop()
            out.append((a,t,n+1,s+v,max(h,v)))
        else:
            out.append((t,t,1,v,v))
    return out
