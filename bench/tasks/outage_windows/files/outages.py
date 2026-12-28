from windows import Windows


class Calendar(Windows):
    def __init__(self, n):
        super().__init__(n)
        self.jobs = {}

    def set(self, id, span):
        if span is None:
            old = self.jobs.pop(id, None)
            if old is not None:
                self.paint(*old, False)
        else:
            self.jobs[id] = span
            self.paint(*span, True)


if __name__ == '__main__':
    c = Calendar(12)
    c.set(1, (3, 10))
    c.set(2, (2, 7))
    c.set(2, None)
    assert c.inspect(0, 12) == (5, 2, (0, 3))
