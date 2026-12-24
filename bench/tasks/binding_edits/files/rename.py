from syntax import bindings


def rename(text, edits):
    for start, target in sorted(bindings(text).items(), reverse=True):
        if target in edits:
            end = start
            while end < len(text) and text[end].isalnum():
                end += 1
            text = text[:start] + edits[target] + text[end:]
    return text


if __name__ == '__main__':
    s = 'let x = x; { let x = x; x.x; } x;'
    assert rename(s, {4:'outer'}) == 'let outer = x; { let x = outer; x.x; } outer;'
