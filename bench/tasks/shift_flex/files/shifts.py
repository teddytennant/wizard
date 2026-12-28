def audit(costs, fees, probes):
    # Book the cheaper shift on each line before charging cross-line fees.
    bits = [int(y < x) for x,y in costs]
    total = sum(row[b] for row,b in zip(costs,bits))
    total += sum(w for i,a,j,b,w in fees if bits[i]==a and bits[j]==b)
    answers = [len(bits) if bits[i]==a and bits[j]==b else None for i,a,j,b in probes]
    return total, ''.join(map(str,bits)), answers


if __name__ == '__main__':
    assert audit([(0,1)]*2, [(0,0,1,0,5)], [(1,1,1,1)]) == (1,'01',[2])
