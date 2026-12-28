"""Undo records. Each entry lists what one edit or batch replaced."""


class History:
    def __init__(self, limit=1000):
        self.entries = []
        self.limit = limit

    def push(self, entry):
        if entry:
            self.entries.append(entry)
            del self.entries[: -self.limit]

    def pop(self):
        return self.entries.pop() if self.entries else None
