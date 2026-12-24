def pick(kit, free):
    if kit[0] == 'part':
        _, part, count, cost = kit
        if free[part] < count:
            raise ValueError('short')
        free[part] -= count
        return cost, (), ((part, count),)
    if kit[0] == 'one':
        for i, child in enumerate(kit[1]):
            try:
                price, choices, parts = pick(child, free)
                return price, (i,) + choices, parts
            except ValueError:
                continue
        raise ValueError('no choice')
    total, path, used = 0, (), ()
    for child in kit[1]:
        price, choices, parts = pick(child, free)
        total += price
        path += choices
        used += parts
    return total, path, used
