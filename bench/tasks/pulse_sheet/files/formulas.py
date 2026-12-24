def evaluate(expr, read):
    if isinstance(expr, int):
        return expr
    op, *args = expr
    values = [read(a) for a in args]
    if op == 'add':
        return sum(values)
    return values[1] if values[0] else values[2]
