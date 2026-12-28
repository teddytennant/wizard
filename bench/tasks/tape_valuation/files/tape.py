from marks import Marks


class Tape:
    def __init__(self, n):
        self.marks = Marks(n)
        self.rows = {}

    def mark(self, tick, price):
        self.marks.set(tick, price)

    def fill(self, id, row):
        if row is None:
            self.rows.pop(id, None)
        else:
            t, u = row
            self.rows[id] = t, u, self.marks.lookup(t)

    def value(self, lo, hi):
        count = qty = total = 0
        for t, u, price in self.rows.values():
            if lo <= t < hi and price:
                count += 1
                qty += u
                total += price*u
        return count, qty, total


if __name__ == '__main__':
    t = Tape(10)
    t.fill(1, (8, 5))
    t.mark(8, -3)
    assert t.value(7, 9) == (1, 5, -15)
