"""Evaluates one formula. lookup(cell) gives the current value of a cell."""

from .errors import DIV0, NAME, VALUE, Error
from .functions import first_error
from .refs import expand


def evaluate(node, names, funcs, lookup):
    value = _value(node, names, funcs, lookup)
    return 0 if value is None else value


def _value(node, names, funcs, lookup):
    kind = node[0]
    if kind == "num":
        return node[1]
    if kind == "ref":
        return lookup(node[1])
    if kind == "range":
        return VALUE
    if kind == "name":
        target = names.get(node[1])
        if target is None:
            return NAME
        if target[0] == "ref":
            return lookup(target[1])
        return VALUE
    if kind == "neg":
        v = _value(node[1], names, funcs, lookup)
        return v if isinstance(v, Error) else -(v or 0)
    if kind == "bin":
        left = _value(node[2], names, funcs, lookup)
        right = _value(node[3], names, funcs, lookup)
        return first_error((left, right)) or _apply(node[1], left or 0, right or 0)
    return _call(node[1], node[2], names, funcs, lookup)


def _apply(op, a, b):
    if op == "+":
        return a + b
    if op == "-":
        return a - b
    if op == "*":
        return a * b
    if op == "/":
        return a // b if b else DIV0
    if op == "=":
        return int(a == b)
    if op == "<>":
        return int(a != b)
    if op == "<":
        return int(a < b)
    if op == ">":
        return int(a > b)
    if op == "<=":
        return int(a <= b)
    return int(a >= b)


def _call(func, args, names, funcs, lookup):
    if func == "IF":
        if len(args) != 3:
            return VALUE
        cond = _value(args[0], names, funcs, lookup)
        if isinstance(cond, Error):
            return cond
        return _value(args[1] if cond else args[2], names, funcs, lookup)
    if func == "IFERROR":
        if len(args) != 2:
            return VALUE
        v = _value(args[0], names, funcs, lookup)
        if isinstance(v, Error):
            v = _value(args[1], names, funcs, lookup)
        return v
    if func == "ISERROR":
        if len(args) != 1:
            return VALUE
        v = _value(args[0], names, funcs, lookup)
        return int(isinstance(v, Error))
    values = []
    for arg in args:
        target = names.get(arg[1]) if arg[0] == "name" else arg
        if target is not None and target[0] == "range":
            values.extend(lookup(cell) for cell in expand(target[1], target[2]))
        else:
            values.append(_value(arg, names, funcs, lookup))
    fn = funcs.get(func)
    if fn is None:
        return NAME
    return fn(values)
