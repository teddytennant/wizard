from formulas import evaluate


class Sheet:
    def __init__(self, done):
        self.done = done
        self.defs = {}
        self.cache = {}

    def put(self, name, expr):
        self.defs[name] = expr
        self.cache.pop(name, None)

    def get(self, name):
        if name in self.cache:
            value, deps = self.cache[name]
            if all(self.cache[d][0] == v for d, v in deps.items() if d in self.cache):
                return value
        deps = {}

        def read(d):
            deps[d] = self.get(d)
            return deps[d]

        result = evaluate(self.defs.get(name, 0), read)
        self.cache[name] = result, deps
        self.done(name, result)
        return result


if __name__ == '__main__':
    s = Sheet(print)
    s.put('bill', ('add', 'rent', 'fees'))
    assert s.get('bill') == 0
    s.put('fees', 12)
    assert s.get('bill') == 12
