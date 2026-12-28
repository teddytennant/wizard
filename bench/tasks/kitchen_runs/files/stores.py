def runs(needs, stock, size, life):
    available = sum(n for end, n in stock)
    result = []
    for day, n in needs:
        available -= n
        if available < 0:
            count = (-available+size-1)//size
            result.append((day, count))
            available += count*size
    return result
