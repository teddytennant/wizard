import archive


class Replica:
    def __init__(self, actor):
        self.actor, self.rev, self.notes = actor, 0, {}

    def ingest(self, blob):
        actor, rev, notes = archive.read(blob)
        if rev >= self.rev:
            self.notes.update(notes)
            self.rev = rev

    def edit(self, changes):
        self.rev += 1
        for key, text in changes.items():
            if text is None:
                self.notes.pop(key, None)
            else:
                self.notes[key] = text

    def versions(self, key):
        return {self.actor: (self.rev, self.notes[key])} if key in self.notes else {}

    def dump(self):
        return archive.write(self.actor, self.rev, self.notes)


if __name__ == '__main__':
    a, b = Replica('a'), Replica('b')
    old = b'["a",7,{"x":"old","y":"keep"}]'
    a.ingest(old)
    b.ingest(old)
    a.edit({'x': None})
    b.edit({'x': 'new'})
    b.ingest(a.dump())
    b.ingest(old)
    assert b.versions('x') == {'b': (1, 'new')}
    assert b.versions('y') == {'a': (7, 'keep')}
    assert b.dump() == b'{"live":[["x","b",1,"new"],["y","a",7,"keep"]],"seen":{"a":8,"b":1}}'
