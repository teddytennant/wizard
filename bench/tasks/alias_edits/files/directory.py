from contextlib import contextmanager
from aliases import Index

class Directory:
    def __init__(self, notify):
        self.notify, self.index, self.pending = notify, Index(), []

    def names(self, uid): return self.index.users.get(uid, ())
    def owner(self, alias): return self.index.reverse.get(alias)

    def replace(self, rows):
        for uid, names in rows:
            self.pending.append((uid, self.names(uid), names))
            self.index.set(uid, names)

    @contextmanager
    def edit(self):
        yield
        for event in self.pending:
            self.notify(*event)
        self.pending.clear()

if __name__ == '__main__':
    events = []
    d = Directory(lambda *e: events.append(e))
    with d.edit():
        d.replace([('u', ('x',))]); d.replace([('u', ())])
    assert not events
