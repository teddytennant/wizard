def connected(events):
    edges = set()
    answers = []
    for op, u, v in events:
        if op == '+': edges.add((u,v))
        if op == '-': edges.discard((u,v))
        if op == '?': answers.append((u,v) in edges)
    return answers
