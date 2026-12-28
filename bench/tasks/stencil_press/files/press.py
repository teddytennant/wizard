from film import read, write


def expose(width, height, layers):
    sheet = [bytearray(width) for _ in range(height)]
    for w, h, data, x, y, turns, mode in layers:
        for j, row in enumerate(read(w, h, data)):
            sheet[y+j][x:x+w] = row
    return write(sheet)


if __name__ == '__main__':
    dot = write([b'\1'])
    stamp = (1, 1, dot, 0, 0, 0, 'xor')
    assert expose(1, 1, [stamp, stamp]) == write([b'\0'])
