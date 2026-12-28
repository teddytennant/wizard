class Rig:
    def __init__(self,n):
        self.parent = [0]*(n+1)
        self.maps = [(0,0,0,0)]*(n+1)
        self.history = []
    def pose(self,i): return self.maps[i]
    def edit(self,line):
        op, node, *args = line.split()
        i = int(node)
        self.history.append((i,self.parent[i],self.maps[i]))
        if op == 'P': self.parent[i] = int(args[0])
        else: self.maps[i] = tuple(map(int,args))
    def undo(self):
        i,p,m = self.history.pop()
        self.parent[i],self.maps[i] = p,m
