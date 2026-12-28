def strip(lo, hi, offers):
    edges = {lo,hi}
    for v,a,b,c,d in offers:
        edges.update(t for t in (a,b) if lo<t<hi)
    out = []
    cuts = sorted(edges)
    for x,y in zip(cuts,cuts[1:]):
        bids = sorted((c+d*(x-a), i) for i,(_,a,b,c,d) in enumerate(offers) if a<=x<b)
        picks = [i for _,i in bids[:2]] + [None,None]
        out.append((x,y,*picks[:2]))
    return out


if __name__ == '__main__':
    offers = [('x',0,5,0,1), ('x',0,4,1,1), ('y',0,5,4,-1)]
    assert strip(0,5,offers) == [(0,3,0,2),(3,5,2,0)]
