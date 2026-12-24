class Postings:
    def __init__(self):
        self.docs = {}
        self.hits = {}

    def put(self, doc, words):
        self.docs[doc] = list(words)
        for pos, word in enumerate(self.docs[doc]):
            self.hits.setdefault(word, {})[doc] = pos

    def drop(self, doc):
        self.docs.pop(doc, None)
