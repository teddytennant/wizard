from datetime import datetime, time, timedelta


class Feed:
    def __init__(self):
        self.records = {}

    def update(self, messages):
        for code, day, index, rev, patch in messages:
            self.records[code, day, index] = patch

    def times(self, trip, day):
        midnight = datetime.combine(day, time())
        result = []
        for i, (_, minute, travel) in enumerate(trip.stops):
            patch = self.records.get((trip.code, day, i), {})
            result.append(midnight + timedelta(minutes=minute + patch.get('delay', 0)))
        return tuple(result)
