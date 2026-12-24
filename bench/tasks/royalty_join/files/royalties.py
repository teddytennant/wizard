from buckets import Buckets


class Royalties:
    def __init__(self):
        self.tables = {'R': Buckets(), 'P': Buckets()}
        self.view = {}

    def get(self, label, market):
        return self.view.get((label, market))

    def edit(self, changes):
        old = self.view.copy()
        for side, key, row in changes:
            self.tables[side].replace(key, row)
        rights = self.tables['R'].by_track
        plays = self.tables['P'].by_track
        self.view.clear()
        for track, rates in rights.items():
            for label, rate in rates.items():
                for market, units in plays.get(track, {}).items():
                    n, k, total = self.get(label, market) or (0, 0, 0)
                    self.view[label, market] = n+1, k+1, total+rate*units
        return {g: (old.get(g), v) for g, v in self.view.items() if old.get(g) != v}


if __name__ == '__main__':
    r = Royalties()
    r.edit([('R', 1, (0, 4, 5)), ('P', 1, (0, 3, 2)), ('P', 2, (0, 3, 2))])
    assert r.get(4, 3) == (2, 1, 20)
