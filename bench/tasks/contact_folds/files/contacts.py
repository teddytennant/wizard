from fields import parse, format_body


def render(prop, width):
    body = format_body(prop)
    parts = [body[i:i+width] for i in range(0, len(body), width)]
    return b'\r\n '.join(parts) + b'\r\n'


class Reader:
    def __init__(self):
        self.buf = b''
        self.start = 0

    def feed(self, data):
        rows = (self.buf + data).split(b'\n')
        self.buf = rows.pop()
        out = []
        for row in rows:
            out.append((self.start, parse(row.strip())))
            self.start += len(row) + 1
        return out

    def finish(self):
        return self.feed(b'\n') if self.buf else []


if __name__ == '__main__':
    p = ('TEL', (('X', 'a:b'),), ('1,2', ''))
    r = Reader()
    assert r.feed(render(p, 8)) == []
    assert r.finish() == [(0, p)]
