class Trails:
    def __init__(self, deltas):
        self.power = deltas[:]
        self.edges = [set() for _ in deltas]

    def set(self, i, d):
        self.power[i] = d

    def join(self, a, b):
        if b in self.edges[a]:
            return False
        self.edges[a].add(b); self.edges[b].add(a)
        return True

    def split(self, a, b):
        if b not in self.edges[a]:
            return False
        self.edges[a].discard(b); self.edges[b].discard(a)
        return True

    def ride(self, a, b, charge, cap):
        todo = [(a,charge)]
        seen = {a}
        while todo:
            i,q = todo.pop()
            q += self.power[i]
            if i == b:
                return (min(cap,q),None) if q >= 0 else (None,i)
            for j in self.edges[i]-seen:
                todo.append((j,q))
                seen.add(j)


if __name__ == '__main__':
    t = Trails([8,-6,1])
    t.join(0,1); t.join(1,2)
    assert t.ride(0,2,0,5) == (None,1)
