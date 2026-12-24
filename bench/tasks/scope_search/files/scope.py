class Scope:
    def __init__(self, samples):
        self.samples = samples
        self.steps = [y-x for x,y in zip(samples, samples[1:])]

    def find(self, a, b, lo, hi, k):
        # Compare increments so the DC bias cancels out.
        clip = self.steps[a:b-1]
        count = 0
        result = None
        for i in range(lo, hi-len(clip)):
            if self.steps[i:i+len(clip)] == clip:
                count += 1
                if count == k:
                    result = i
        return count, result


if __name__ == '__main__':
    view = Scope([6,10,10,8, 0,2,2,1])
    assert view.find(0,4,0,8,2) == (2,4)
