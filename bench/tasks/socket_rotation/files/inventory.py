class Inventory:
    def __init__(self):
        self.idle, self.generation, self.opened = [], 0, 0

    def rotate(self):
        self.generation += 1
        old, self.idle = self.idle, []
        self.opened -= len(old)
        return old
