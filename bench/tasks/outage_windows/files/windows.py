class Windows:
    def __init__(self, n):
        self.blocked = [False] * n

    def paint(self, lo, hi, blocked):
        self.blocked[lo:hi] = [blocked] * (hi-lo)

    def inspect(self, lo, hi):
        total = runs = 0
        best = None
        i = lo
        while i < hi:
            if self.blocked[i]:
                i += 1
                continue
            start = i
            while i < hi and not self.blocked[i]:
                i += 1
            runs += 1
            total += i-start
            if best is None or i-start >= best[1]-best[0]:
                best = start, i
        return total, runs, best
