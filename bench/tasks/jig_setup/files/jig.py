class Jig:
    def __init__(self,limits):
        self.limits = limits
        self.cards = []
    def fit(self,card):
        for row in card.split(';'):
            a,b,c = row.replace('=',',').split(',')
            i,p = map(int,a.split(':'))
            j,q = map(int,b.split(':'))
            self.cards.append((i,p,j,q,int(c)))
    def undo(self): self.cards.pop()
    def span(self,i):
        for a,p,b,q,c in self.cards:
            if i==a==b and p+q: return c//(p+q),0,1
        return 0,1,self.limits[i]+1
