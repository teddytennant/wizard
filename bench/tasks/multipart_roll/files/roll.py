from parts import encode, decode


def dump(token, rows):
    marker = b'--' + token
    return b''.join(marker + b'\r\n' + encode(*row) for row in rows) + marker + b'--\r\n'


class Reader:
    def __init__(self, token):
        self.marker = b'--' + token
        self.buf = b''
        self.offset = 0

    def feed(self, chunk):
        parts = (self.buf + chunk).split(self.marker)
        self.buf = parts.pop()
        out = []
        for part in parts:
            if part:
                out.append((self.offset, decode(part.lstrip())))
            self.offset += len(self.marker) + len(part)
        return out

    def finish(self):
        return []


if __name__ == '__main__':
    p = ('night', b'--abc')
    assert Reader(b'abc').feed(dump(b'abc', [p])) == [(0, p)]
