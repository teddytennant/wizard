"""Keeps formula values up to date.

Every formula has an edge to each cell it mentions. After an edit the cells
downstream of it are evaluated again, nearest first.
"""

from collections import deque

from .errors import CYCLE
from .evaluate import evaluate
from .refs import expand


def mentioned(node, names):
    """The cells a formula could read."""
    kind = node[0]
    if kind == "ref":
        yield node[1]
    elif kind == "range":
        yield from expand(node[1], node[2])
    elif kind == "name":
        target = names.get(node[1])
        if target is not None:
            yield from mentioned(target, names)
    elif kind == "neg":
        yield from mentioned(node[1], names)
    elif kind == "bin":
        yield from mentioned(node[2], names)
        yield from mentioned(node[3], names)
    elif kind == "call":
        for arg in node[2]:
            yield from mentioned(arg, names)


class Engine:
    def __init__(self, names, funcs):
        self.names = names
        self.funcs = funcs
        self.formulas = {}  # cell -> parsed formula
        self.values = {}  # cell -> value; empty cells are absent
        self.readers = {}  # cell -> formula cells that mention it

    def set_literal(self, cell, value):
        self.formulas.pop(cell, None)
        if value is None:
            self.values.pop(cell, None)
        else:
            self.values[cell] = value

    def set_formula(self, cell, node):
        self.formulas[cell] = node
        for dep in mentioned(node, self.names):
            self.readers.setdefault(dep, set()).add(cell)

    def _in_cycle(self, start):
        seen = set()
        todo = list(self.readers.get(start, ()))
        while todo:
            cell = todo.pop()
            if cell == start:
                return True
            if cell not in seen:
                seen.add(cell)
                todo.extend(self.readers.get(cell, ()))
        return False

    def _evaluate(self, cell):
        if self._in_cycle(cell):
            return CYCLE
        return evaluate(self.formulas[cell], self.names, self.funcs, self.values.get)

    def recalculate(self, changed, forced):
        """changed: cells whose content was edited. forced: formula cells that
        must be evaluated whatever they read."""
        queue = deque(sorted(forced))
        for cell in sorted(changed):
            queue.extend(sorted(self.readers.get(cell, ())))
        while queue:
            cell = queue.popleft()
            if cell not in self.formulas:
                continue
            value = self._evaluate(cell)
            if value != self.values.get(cell) or cell in forced:
                self.values[cell] = value
                if value != CYCLE:
                    queue.extend(sorted(self.readers.get(cell, ())))
