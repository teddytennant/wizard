from coords import Index


def apply(text, edits, marks, encoding='utf-16'):
    old = Index(text, encoding)
    undo = []
    for a, b, value in sorted(edits, reverse=True):
        lo, hi = old.offset(a), old.offset(b)
        undo.append((a, b, text[lo:hi]))
        text = text[:lo] + value + text[hi:]
    return text, list(marks), undo
