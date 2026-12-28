"""Turns the text after "=" into a tree of tuples.

("num", n)            ("ref", cell)          ("range", first, last)
("name", name)        ("neg", node)          ("bin", op, left, right)
("call", FUNC, [args])
"""

import re

from .refs import CELL

TOKEN = re.compile(r"\s*(?:(\d+)|([A-Za-z_][A-Za-z0-9_]*)|(<>|<=|>=|[-+*/=<>(),:]))")


def tokens(text):
    pos = 0
    out = []
    text = text.rstrip()
    while pos < len(text):
        m = TOKEN.match(text, pos)
        if not m:
            raise ValueError(f"cannot read formula at {text[pos:]!r}")
        num, word, op = m.groups()
        if num:
            out.append(("num", int(num)))
        elif word:
            out.append(("word", word))
        else:
            out.append(("op", op))
        pos = m.end()
    out.append(("end", ""))
    return out


class Parser:
    def __init__(self, text):
        self.toks = tokens(text)
        self.i = 0

    def peek(self):
        return self.toks[self.i]

    def take(self):
        tok = self.toks[self.i]
        self.i += 1
        return tok

    def expect(self, op):
        if self.take() != ("op", op):
            raise ValueError(f"expected {op!r}")

    def binary(self, ops, operand):
        node = operand()
        while self.peek()[0] == "op" and self.peek()[1] in ops:
            op = self.take()[1]
            node = ("bin", op, node, operand())
        return node

    def comparison(self):
        return self.binary(("=", "<>", "<", ">", "<=", ">="), self.sum)

    def sum(self):
        return self.binary(("+", "-"), self.term)

    def term(self):
        return self.binary(("*", "/"), self.atom)

    def atom(self):
        kind, value = self.take()
        if kind == "num":
            return ("num", value)
        if (kind, value) == ("op", "-"):
            return ("neg", self.atom())
        if (kind, value) == ("op", "("):
            node = self.comparison()
            self.expect(")")
            return node
        if kind != "word":
            raise ValueError(f"unexpected {value!r}")
        if self.peek() == ("op", "("):
            return self.call(value.upper())
        if CELL.match(value):
            if self.peek() == ("op", ":"):
                self.take()
                kind, last = self.take()
                if kind != "word" or not CELL.match(last):
                    raise ValueError("bad range")
                return ("range", value, last)
            return ("ref", value)
        return ("name", value)

    def call(self, func):
        self.expect("(")
        args = []
        if self.peek() != ("op", ")"):
            args.append(self.comparison())
            while self.peek() == ("op", ","):
                self.take()
                args.append(self.comparison())
        self.expect(")")
        return ("call", func, args)


def parse(text):
    p = Parser(text)
    node = p.comparison()
    if p.peek()[0] != "end":
        raise ValueError(f"unexpected {p.peek()[1]!r}")
    return node


def names_in(node):
    """The names a formula mentions."""
    if node[0] == "name":
        yield node[1]
    elif node[0] == "neg":
        yield from names_in(node[1])
    elif node[0] == "bin":
        yield from names_in(node[2])
        yield from names_in(node[3])
    elif node[0] == "call":
        for arg in node[2]:
            yield from names_in(arg)
