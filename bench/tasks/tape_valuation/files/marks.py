class Marks:
    def __init__(self, n):
        self.prices = [None] * n

    def set(self, tick, price):
        self.prices[tick] = price

    def lookup(self, tick):
        for i in range(tick - 1, -1, -1):
            if self.prices[i] is not None:
                return self.prices[i]
