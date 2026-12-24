from changes import combine


class Outbox:
    def __init__(self):
        self.pending = {}
        self.seq = 0

    def push(self, key, patch, reset=False):
        self.seq += 1
        self.pending.setdefault(key, []).append((self.seq, key, reset, patch))
        return self.seq

    def send(self, limit, prepare, finish):
        rows = [combine(group) for group in list(self.pending.values())[:limit]]
        by_id = {seq: key for seq, key, *_ in rows}
        tickets = {t: by_id[i] for i, t in prepare(tuple(rows))}
        for t, ok in finish(tuple(tickets)):
            if ok:
                del self.pending[tickets[t]]


if __name__ == '__main__':
    q = Outbox()
    q.push('a', {'x': 'old'})
    q.push('b', {})

    def stage(rows):
        q.push('a', {'x': None})
        yield 2, 'B'
        yield 1, 'A'

    def commit(tickets):
        assert tickets == ('A', 'B')
        yield 'B', False

    q.send(2, stage, commit)
    q.push('b', {'y': None}, True)
    q.send(1, None, lambda ts: [(ts[0], True)])

    def retry(rows):
        assert rows == ((2, 'b', True, {}), (3, 'a', False, {'x': None}))
        return []

    q.send(2, retry, None)
