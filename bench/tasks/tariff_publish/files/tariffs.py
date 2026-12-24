from bands import overlay


class Tariffs:
    def __init__(self, end, stage):
        self.end, self.stage = end, stage
        self.versions = [()]
        self.tokens = {}

    def head(self):
        return len(self.versions)-1

    def read(self, v):
        return self.versions[v]

    def publish(self, token, base, edits):
        if token in self.tokens:
            return self.tokens[token]
        result = overlay(self.read(base), edits)
        self.versions.append(result)
        for lo, hi, price in result:
            self.stage(self.head(), lo, hi, None, price)
        self.tokens[token] = self.head()
        return self.head()


if __name__ == '__main__':
    t = Tariffs(20, lambda *args: lambda: None)
    t.publish('a', 0, [(0,20,1), (3,17,None)])
    assert t.read(1) == ((0,3,1),(17,20,1))
