from dataclasses import dataclass


@dataclass
class Order:
    id: str
    owner: str
    side: str
    price: int
    qty: int
    peak: int

    @property
    def shown(self):
        return min(self.peak, self.qty)


def prices(side):
    return range(100, 0, -1) if side == 'B' else range(1, 101)
