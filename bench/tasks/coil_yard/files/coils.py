class Yard:
    def __init__(self):
        self.stock = {chr(i):[] for i in range(65,91)}
        self.saved = []
    def front(self,a,n): return sum(self.stock[a][:n])
    def post(self,s):
        self.saved.append(self.stock.copy())
        costs = []
        for row in s.split(';'):
            op,a,*args = row.split()
            if op=='B':
                n = int(args[0])
                self.stock[a].extend([round(float(args[1])*100/n)]*n)
            elif op=='R': self.stock[a].reverse()
            else:
                n = int(args[-1])
                if op=='S': costs.append(self.front(a,n))
                else: self.stock[args[0]].extend(self.stock[a][:n])
                del self.stock[a][:n]
        return tuple(costs)
    def undo(self): self.stock = self.saved.pop()
    def redo(self): raise ValueError
