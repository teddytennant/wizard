from postings import Postings


class Search(Postings):
    def find(self, pattern, slack):
        out = []
        for doc in self.hits.get(pattern[0], {}):
            if doc not in self.docs:
                continue
            start = self.hits[pattern[0]][doc]
            stop = start + len(pattern)
            if tuple(self.docs[doc][start:stop]) == pattern:
                out.append((doc, start, stop))
        return sorted(out)


if __name__ == '__main__':
    s = Search()
    s.put(5, iter(['a', 'x', 'b', 'a']))
    assert s.find(('a', 'b'), 1) == [(5, 0, 3)]
