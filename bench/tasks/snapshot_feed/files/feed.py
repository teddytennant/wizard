from history import timeline, apply


def changes(records, cuts):
    events = timeline(records)
    i = 0
    out = []
    state = {}
    for t in cuts:
        before = state.copy()
        while i < len(events) and events[i][0] <= t:
            apply(state,events[i])
            i += 1
        for k in sorted(state):
            if before.get(k) != state[k]:
                out.append((t,k,state[k]))
    return out


if __name__ == '__main__':
    rs = [(1,b'x',None,b''),(3,b'',b'y',None),(1,b'y',None,b'a')]
    assert changes(rs,[2,3]) == [(2,b'x',b''),(2,b'y',b'a'),(3,b'x',None)]
