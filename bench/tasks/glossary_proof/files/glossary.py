import re


def proof(text, rules):
    words = list(re.finditer(r'\w+',text))
    keys = [m[0].lower() for m in words]
    hits = {}
    for j,(phrase,lo,hi,p) in enumerate(rules):
        pattern = re.findall(r'\w+',phrase.lower())
        for i,m in enumerate(words):
            if lo <= m.start() < hi and keys[i:i+len(pattern)] == pattern:
                end = words[i+len(pattern)-1].end()
                hits.setdefault(m.start(),[]).append((p,end,j))
    return [(s,*max(group)[1:],len(group)) for s,group in sorted(hits.items())]


if __name__ == '__main__':
    assert proof('Straße! X',[('STRASSE x',0,9,2)]) == [(0,9,0,1)]
