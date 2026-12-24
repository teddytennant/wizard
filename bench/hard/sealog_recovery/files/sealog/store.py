from dataclasses import dataclass, field


class Store:
    """The key-value state a log describes."""

    def __init__(self):
        self.data = {}

    def put(self, key, value):
        self.data[key] = value

    def delete(self, key):
        self.data.pop(key, None)

    def append(self, key, data):
        self.data[key] = self.data.get(key, b"") + data

    def add(self, key, delta):
        self.data[key] = str(int(self.data.get(key, b"0")) + delta).encode()

    def clear(self):
        self.data.clear()


@dataclass
class Result:
    state: dict = field(default_factory=dict)
    damaged: list = field(default_factory=list)
    discarded: list = field(default_factory=list)
    rejected: int = 0
