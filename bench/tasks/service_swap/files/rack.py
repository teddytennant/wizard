from topology import order

class Rack:
    def __init__(self, start, stop):
        self.start, self.stop = start, stop
        self.spec, self.handles = {}, {}

    def live(self): return self.handles.copy()
    def apply(self, spec):
        for name in order(spec):
            if self.spec.get(name) != spec[name]:
                rev, deps = spec[name]
                old = self.handles.get(name)
                self.handles[name] = self.start(name, rev, tuple(self.handles[d] for d in deps))
                if old is not None:
                    self.stop(old)
        self.spec = spec

if __name__ == '__main__':
    r = Rack(lambda *a: object(), lambda h: None)
    r.apply({'web': ('v1', ())}); r.apply({})
    assert not r.live()
