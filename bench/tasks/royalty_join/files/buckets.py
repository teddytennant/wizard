class Buckets:
    def __init__(self):
        self.rows = {}
        self.by_track = {}

    def replace(self, key, row):
        if row is None:
            self.rows.pop(key, None)
            return
        self.rows[key] = row
        track, group, value = row
        self.by_track.setdefault(track, {})[group] = value
