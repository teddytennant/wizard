def leb(n):
    out = bytearray()
    while n >= 128:
        out.append(128 | (n & 127))
        n >>= 7
    out.append(n)
    return out


def block(codes):
    w = max(map(int.bit_length, codes))
    word = sum(x << (i*w) for i,x in enumerate(codes))
    return bytes([w]) + word.to_bytes((w*len(codes)+7)//8, 'little')


def read(data, pos, n):
    w = data[pos]
    end = pos+1+(n*w+7)//8
    word = int.from_bytes(data[pos+1:end], 'little')
    return [(word >> (i*w)) & ((1<<w)-1) for i in range(n)], end
