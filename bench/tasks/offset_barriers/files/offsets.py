class Cursor:
    def __init__(self):
        self.pending = []
        self.ready = self.saved = None

    def track(self, n):
        self.pending.append(n)

    def finish(self, n):
        self.pending.remove(n)
        self.ready = n
