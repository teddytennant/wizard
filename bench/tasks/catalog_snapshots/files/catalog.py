from changes import Changes


class Catalog:
    def __init__(self):
        self.data = {}
        self.revision = 0

    def begin(self):
        return Transaction(self)


class Transaction(Changes):
    def __init__(self, catalog):
        super().__init__(catalog.data)
        self.catalog = catalog

    def get(self, key):
        return self.data.get(key)

    def scan(self, prefix):
        return tuple((k, v) for k, v in self.data.items() if k.startswith(prefix))

    def put(self, key, value):
        if value is None:
            self.data.pop(key, None)
        else:
            self.data[key] = value

    def commit(self):
        self.catalog.data = self.data
        self.catalog.revision += 1
        return self.catalog.revision


if __name__ == '__main__':
    c = Catalog()
    a, b = c.begin(), c.begin()
    a.scan('lib/')
    b.put('lib/a', '1')
    assert b.commit() == 1 and a.commit() is None
