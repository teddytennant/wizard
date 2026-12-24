def fit(nodes, total):
    children = [[] for _ in nodes]
    for i,(p,*_) in enumerate(nodes):
        if p == -1:
            root = i
        else:
            children[p].append(i)
    widths = {}

    def layout(i, space):
        _,lo,hi,t,s,g = nodes[i]
        if not lo <= space <= hi:
            return None
        cost = max((t-space)*s,(space-t)*g)
        if not children[i]:
            widths[i] = space
            return cost
        left = sum(nodes[j][1] for j in children[i])
        for j in children[i]:
            left -= nodes[j][1]
            w = min(nodes[j][2],space-left)
            part = layout(j,w)
            if part is None:
                return None
            cost += part
            space -= w
        return cost if not space else None

    cost = layout(root,total)
    if cost is not None:
        return cost, [widths[i] for i in sorted(widths)]


if __name__ == '__main__':
    assert fit([(-1,0,5,5,0,0),(0,0,5,1,1,1),(0,0,5,4,1,1)],5) == (0,[1,4])
