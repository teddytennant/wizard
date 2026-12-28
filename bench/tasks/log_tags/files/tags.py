class Reader:
    def __init__(self): self.buf, self.pos = b'', 0
    def feed(self, data):
        rows = (self.buf+data).split(b'\n')
        self.buf = rows.pop()
        out = []
        for row in rows:
            fields = row.decode().strip().split(';')
            out.append((self.pos,dict(f.split('=') for f in fields)))
            self.pos += len(row)+1
        return out
    def finish(self): return self.feed(b'\n') if self.buf else []

if __name__ == '__main__':
    assert Reader().feed(b'K=v\\;\n') == [(0,{'k':'v;'})]
