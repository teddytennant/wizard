from paths import plan


class Mover:
    def __init__(self, exists, move):
        self.exists, self.move = exists, move
        self.undo = []

    def apply(self, pairs):
        try:
            for a, b in plan(pairs, self.exists):
                self.move(a, b)
                self.undo.append((b, a))
        except Exception:
            self.recover()
            raise
        self.undo.clear()

    def recover(self):
        while self.undo:
            self.move(*self.undo.pop())


if __name__ == '__main__':
    fs = {'a': 1, 'b': 2}
    def move(a, b):
        assert b not in fs
        fs[b] = fs.pop(a)
    Mover(fs.__contains__, move).apply([('a', 'b'), ('b', 'a')])
    assert fs == {'a': 2, 'b': 1}
