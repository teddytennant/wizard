def wrap(words):
    ends = []
    i = cost = 0
    while i < len(words):
        _, low, target, high, _ = words[i]
        used = -1
        j = i
        while j < len(words) and used + 1 + words[j][0] <= high:
            used += 1 + words[j][0]
            j += 1
        if used < low:
            return None
        cost += (used-target)**2 + words[j-1][4]
        ends.append(j)
        i = j
    return cost, ends


if __name__ == '__main__':
    words = [(2,1,2,5,0), (2,1,5,5,0), (2,3,4,4,0)]
    assert wrap(words) == (0, [1,3])
