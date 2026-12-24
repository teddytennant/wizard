from messages import size


class Reader:
    def __init__(self, limit):
        self.limit = limit
        self.buf = bytearray()
        self.start = 0

    def feed(self, data):
        self.buf.extend(data)
        out = []
        while self.buf:
            n = size(self.buf[0])
            if n > len(self.buf):
                break
            out.append((self.start, bytes(self.buf[:n])))
            del self.buf[:n]
            self.start += n
        return out

    def finish(self):
        return []


if __name__ == '__main__':
    r = Reader(8)
    assert r.feed(bytes.fromhex('c1 01 02')) == [(0,b'\xc1\1'),(2,b'\xc1\2')]
