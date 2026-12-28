from datetime import date, datetime
from services import Trip, dates
from feed import Feed


class Board:
    def __init__(self, trips, exceptions):
        self.trips = {t.code: t for t in trips}
        self.exceptions = exceptions
        self.feed = Feed()

    def update(self, messages):
        self.feed.update(messages)

    def calls(self, code, day):
        return self.feed.times(self.trips[code], day)

    def rides(self, src, dst, lo, hi):
        result = []
        for trip in self.trips.values():
            names = [s[0] for s in trip.stops]
            if src not in names or dst not in names:
                continue
            i, j = names.index(src), names.index(dst)
            for day in dates(trip, self.exceptions):
                times = self.calls(trip.code, day)
                if lo <= times[i] <= hi:
                    result.append((times[i], times[j], trip.code, day, i, j))
        return sorted(result)


if __name__ == '__main__':
    d = date(2026, 5, 1)
    stops = (('A', 1430, 0), ('B', 1440, 8), ('A', 1450, 4), ('B', 1460, 7))
    b = Board([Trip('N', d, d, (), stops)], [('N', d, True)])
    b.update([('N', d, 0, 5, {'delay': 12}), ('N', d, 1, 2, {'skip': True, 'delay': 0})])
    start = datetime(2026, 5, 2, 0, 2)
    end = datetime(2026, 5, 2, 0, 14)
    assert b.calls('N', d)[1:3] == (None, end)
    assert b.rides('A', 'B', start, end) == [(start, end.replace(minute=21), 'N', d, 0, 3)]
