from meter import combine, adjust


class Track:
    def __init__(self, n):
        self.versions = [[(0, n, (0, 0, 0, 0))]]

    def _slice(self, v, lo, hi):
        for start, end, stats in self.versions[v]:
            i, j = max(lo, start), min(hi, end)
            if i < j:
                yield i, j, (*stats[:3], i)

    def _edit(self, v, lo, hi, replacement):
        n = self.versions[v][-1][1]
        spans = list(self._slice(v, 0, lo))
        spans.extend(replacement)
        spans.extend(self._slice(v, hi, n))
        self.versions.append(spans)
        return len(self.versions)-1

    def gain(self, v, lo, hi, a, b):
        return self._edit(v, lo, hi, ((i,j,adjust(s,j-i,a,b))
                          for i,j,s in self._slice(v, lo, hi)))

    def punch(self, v, lo, hi, source):
        return self._edit(v, lo, hi, self._slice(source, lo, hi))

    def read(self, v, lo, hi):
        result = None
        for i, j, stats in self._slice(v, lo, hi):
            result = stats if result is None else combine(result, stats)
        return result


if __name__ == '__main__':
    track = Track(8)
    v = track.gain(0, 0, 8, 1, -2)
    assert track.read(v, 3, 6) == (-6, 12, 2, 3)
