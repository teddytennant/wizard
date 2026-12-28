from rows import parse

class Scan:
    def __init__(self, read):
        self.read, self.end, self.tail = read, 0, b''

    def pump(self, send):
        while data := self.read():
            *lines, self.tail = (self.tail + data).split(b'\n')
            for line in lines:
                self.end += len(line)+1
                send(self.end, parse(line.rstrip(b'\r')))
        if self.tail:
            send(self.end+len(self.tail), parse(self.tail))

if __name__ == '__main__':
    rows = []
    Scan(iter([b'"a\nb",', b'c\n', b'']).__next__).pump(lambda *r: rows.append(r))
    assert rows == [(8, ('a\nb','c'))]
