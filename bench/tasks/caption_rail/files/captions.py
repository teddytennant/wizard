def retime(cues):
    times = []
    cost = 0
    for t,e,l,a,b,d,g in cues:
        if times:
            a, b = max(a, end), min(b, limit)
        if a > b:
            return None
        x = min(b, max(t,a))
        times.append(x)
        cost += max(e*(t-x), l*(x-t))
        end, limit = x+d, x+d+g
    return cost, times, times.copy()


if __name__ == '__main__':
    assert retime([(7,1,1,0,9,2,1), (5,1,1,0,9,1,0)]) == (4,[3,5],[7,9])
