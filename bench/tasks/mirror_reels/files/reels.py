from itertools import groupby


def pack(reels):
    rows = sorted((s[j:]+s[:j], i, j) for i,s in enumerate(reels) for j in range(len(s)))
    starts = {i:k for k,(_,i,j) in enumerate(rows) if not j}
    column = (s[-1] for s,i,j in rows)
    return (tuple(map(len,reels)), tuple(starts[i] for i in range(len(reels))),
            tuple((v,len(list(g))) for v,g in groupby(column)))


def unpack(packet):
    sizes, anchors, runs = packet
    col = [v for v,n in runs for _ in range(n)]
    rows = [b''] * len(col)
    for _ in range(max(sizes, default=0)):
        rows = sorted(bytes([v])+s for v,s in zip(col,rows))
    return [rows[a][:n] for a,n in zip(anchors,sizes)]


if __name__ == '__main__':
    data = [b'\x80a', b'\x80b']
    frame = ((2,2), (3,2), ((128,2),(98,1),(97,1)))
    assert pack(data) == frame and unpack(frame) == data
