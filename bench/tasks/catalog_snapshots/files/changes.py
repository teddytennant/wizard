class Changes:
    def __init__(self, data):
        self.data = data.copy()
        self.marks = {}

    def mark(self, name):
        self.marks[name] = self.data.copy()

    def rewind(self, name):
        self.data = self.marks[name]

    def release(self, name):
        del self.marks[name]
