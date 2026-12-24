class Banner:
    def __init__(self, columns):
        self.columns = columns[:]

    def edit(self, i, column):
        self.columns[i] = column

    def read(self, i):
        # Sell the most valuable slot first.
        offers = []
        used = []
        for j, (mask,a,b,c) in enumerate(self.columns):
            used.append(mask)
            offers.append((c,j,4))
            if j+1 < len(self.columns):
                offers.extend([(a,j,1),(b,j,2)])
        score = code = 0
        for bid,j,k in sorted(offers, reverse=True):
            if bid <= 0:
                break
            if k == 4:
                if used[j]:
                    continue
                used[j] = 3
            else:
                if (used[j] | used[j+1]) & k:
                    continue
                used[j] |= k
                used[j+1] |= k
            score += bid
            if i == j:
                code += k
        return score,1,code,code


if __name__ == '__main__':
    b = Banner([(0,4,4,5), (0,0,0,1)])
    assert b.read(0) == (8,1,3,3)
