from pixels import pack, unpack


class Writer:
    def __init__(self, width):
        self.width = width
        self.above = None

    def write(self, row):
        body = pack(row, self.above)
        self.above = row
        return len(body).to_bytes(2, 'little') + body


class Reader:
    def __init__(self, width):
        self.width = width
        self.above = None
        self.buf = b''

    def feed(self, data):
        self.buf += data
        if len(self.buf) < 2:
            return []
        end = 2 + int.from_bytes(self.buf[:2], 'little')
        if end > len(self.buf):
            return []
        self.above = unpack(self.buf[2:end], self.width, self.above)
        self.buf = self.buf[end:]
        return [self.above]

    def finish(self):
        return []


if __name__ == '__main__':
    w = Writer(4)
    assert w.write(b'zzzz') == b'\x02\x00\x82z'
    assert Reader(4).feed(b'\x01\x00\xc3') == [None]
