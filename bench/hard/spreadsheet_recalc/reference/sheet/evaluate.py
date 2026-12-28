"""Evaluates one formula.

The evaluator is a generator: it yields the name of each cell it needs and is
sent that cell's value. This keeps long chains of cells off the Python stack.
"""

from .errors import DIV0, NAME, VALUE, Error
from .functions import first_error
from .refs import expand


def evaluate(node, names, funcs):
    value = yield from _value(node, names, funcs)
    return 0 if value is None else value


def _value(node, names, funcs):
    kind = node[0]
    if kind == "num":
        return node[1]
    if kind == "ref":
        return (yield node[1])
    if kind == "range":
        return VALUE
    if kind == "name":
        target = names.get(node[1])
        if target is None:
            return NAME
        if target[0] == "ref":
            return (yield target[1])
        return VALUE
    if kind == "neg":
        v = yield from _value(node[1], names, funcs)
        return v if isinstance(v, Error) else -(v or 0)
    if kind == "bin":
        left = yield from _value(node[2], names, funcs)
        right = yield from _value(node[3], names, funcs)
        return first_error((left, right)) or _apply(node[1], left or 0, right or 0)
    return (yield from _call(node[1], node[2], names, funcs))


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


def _call(func, args, names, funcs):
    if func == "IF":
        if len(args) != 3:
            return VALUE
        cond = yield from _value(args[0], names, funcs)
        if isinstance(cond, Error):
            return cond
        return (yield from _value(args[1] if cond else args[2], names, funcs))
    if func == "IFERROR":
        if len(args) != 2:
            return VALUE
        v = yield from _value(args[0], names, funcs)
        if isinstance(v, Error):
            v = yield from _value(args[1], names, funcs)
        return v
    if func == "ISERROR":
        if len(args) != 1:
            return VALUE
        v = yield from _value(args[0], names, funcs)
        return int(isinstance(v, Error))
    values = []
    for arg in args:
        target = names.get(arg[1]) if arg[0] == "name" else arg
        if target is not None and target[0] == "range":
            for cell in expand(target[1], target[2]):
                values.append((yield cell))
        else:
            values.append((yield from _value(arg, names, funcs)))
    fn = funcs.get(func)
    if fn is None:
        return NAME
    return fn(values)
