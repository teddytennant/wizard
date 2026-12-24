from collections import defaultdict
from levels import Order, prices


class Book:
    def __init__(self):
        self.levels = defaultdict(dict)
        self.live = {}

    def resize(self, id, qty):
        o = self.live.get(id)
        if o:
            o.qty = qty
            if not qty:
                del self.levels[o.side, o.price][id]
                del self.live[id]

    def send(self, id, owner, side, price, qty, peak, fok=False):
        other = 'S' if side == 'B' else 'B'
        fills = []
        for p in prices(other):
            if (p > price if side == 'B' else p < price):
                break
            level = self.levels[other, p]
            while level and qty:
                o = next(iter(level.values()))
                if o.owner == owner:
                    self.resize(o.id, 0)
                    continue
                size = min(qty, o.shown)
                fills.append((o.id, p, size))
                self.resize(o.id, o.qty-size)
                qty -= size
        if qty:
            if fok:
                return None
            o = Order(id, owner, side, price, qty, peak)
            self.levels[side, price][id] = self.live[id] = o
        return fills

    def depth(self):
        rows = []
        for side in 'BS':
            for p in prices(side):
                orders = self.levels[side, p].values()
                if orders:
                    rows.append((side, p, sum(o.shown for o in orders), sum(o.qty for o in orders)))
        return rows


if __name__ == '__main__':
    b = Book()
    b.send('a', 'x', 'S', 5, 10, 3)
    b.send('b', 'y', 'B', 5, 1, 1)
    assert b.depth() == [('S', 5, 2, 9)]
