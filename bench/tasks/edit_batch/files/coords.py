class Index:
    def __init__(self, text, encoding):
        self.lines = text.splitlines(keepends=True)
        self.encoding = encoding

    def offset(self, pos):
        line, col = pos
        return sum(map(len, self.lines[:line])) + col

    def position(self, offset):
        for line, s in enumerate(self.lines):
            if offset <= len(s):
                return line, offset
            offset -= len(s)
        return len(self.lines), 0
