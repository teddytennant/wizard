from contextlib import contextmanager
from kits import pick


class Depot:
    def __init__(self, stock):
        self.counts = stock
        self.orders = {}

    def current(self, order):
        return self.orders.get(order, (0,0,(),()))

    def free(self):
        return self.counts.copy()

    def replace(self, order, base, kit):
        for part, count in self.current(order)[3]:
            self.counts[part] += count
        result = base+1, *pick(kit, self.counts)
        self.orders[order] = result
        return result

    @contextmanager
    def draft(self):
        old = self.orders.copy()
        try:
            yield
        except Exception:
            self.orders = old
            raise


if __name__ == '__main__':
    d = Depot({'plug':1})
    d.replace('kit', 0, ('one', (('part','plug',1,9), ('all',()))))
    assert d.free() == {'plug':1}
