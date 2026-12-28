class Dispatch:
    def __init__(self, n, roads):
        self.roads = [[] for _ in range(n)]
        for a, b, t in roads:
            self.roads[a].append((b, t))
            self.roads[b].append((a, t))
        self.free = [0] * n

    def staff(self, site, count):
        self.free[site] = count

    def survey(self, site, budget):
        # Walk the catchment, skipping roads outside the response SLA.
        crews = minutes = 0
        stack = [(site, -1, 0)]
        while stack:
            u, parent, elapsed = stack.pop()
            crews += self.free[u]
            if self.free[u]:
                minutes += elapsed
            for v, t in self.roads[u]:
                if v != parent and elapsed + t < budget:
                    stack.append((v, u, elapsed + t))
        return crews, minutes


if __name__ == '__main__':
    d = Dispatch(3, [(1, 0, 7), (2, 1, 3)])
    d.staff(0, 4)
    d.staff(1, 2)
    assert d.survey(2, 10) == (6, 46)
