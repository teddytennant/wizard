def allocate(total, weights, caps):
    if total > sum(caps):
        raise ValueError("not enough room")
    weight = sum(weights)
    shares = [total * w / weight for w in weights]
    result = [min(int(share), cap) for share, cap in zip(shares, caps)]
    left = total - sum(result)
    for i in sorted(range(len(result)), key=lambda i: -shares[i]):
        if left and result[i] < caps[i]:
            result[i] += 1
            left -= 1
    return result
