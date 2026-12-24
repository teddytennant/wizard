class Index:
    def __init__(self): self.rules, self.ready = {}, {}
    def get(self, product): return self.ready.get(product)
    def edit(self, changes):
        out = {}
        for i,spec in changes:
            self.rules[i] = spec
            if spec:
                k,d,req = spec
                t = d+max((self.ready[x][0] for x in req),default=0)
                out[k] = self.ready[k] = t,(i,)
        return out

if __name__ == '__main__':
    a = Index(); a.edit([(1,(0,1,())),(2,(0,1,()))])
    assert a.get(0) == (1,(1,2))
