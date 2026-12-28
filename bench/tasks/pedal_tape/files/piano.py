class Tape:
    def __init__(self):
        self.keys = {}
        self.time = 0
        self.history = []
    def play(self,data):
        self.history.append(self.keys.copy())
        for i in range(0,len(data),4):
            dt,s,k,v = data[i:i+4]
            self.time += dt*500000
            self.keys[s%16,k] = (1,v,self.time)
        return data
    def voices(self,c,k): return self.keys.get((c,k),(0,0,None))
    def clock(self): return self.time,500000,None
    def undo(self): self.keys = self.history.pop()
