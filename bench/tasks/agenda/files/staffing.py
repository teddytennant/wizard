from shifts import shifts


def coverage(rules, blackouts, lo, hi, minimum):
    spans = []
    for rule in rules:
        for start, end, _ in shifts(rule, lo, hi):
            spans.append((start, end, (rule.owner,)))
    return sorted(spans)
