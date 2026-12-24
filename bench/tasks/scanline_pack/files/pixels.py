def pack(row, above=None):
    if row == above:
        return bytes([191 + len(row)])
    return bytes([len(row) - 1]) + row


def unpack(body, width, above=None):
    out = bytearray()
    i = 0
    while i < len(body):
        c = body[i]
        i += 1
        if c < 128:
            out.extend(body[i:i+c+1])
            i += c + 1
        elif c < 192:
            out.extend(body[i:i+1] * (c - 127))
            i += 1
        else:
            out.extend(above[:c-191])
    return bytes(out)
