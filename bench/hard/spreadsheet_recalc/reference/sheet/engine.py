"""Keeps formula values up to date.

For every formula cell the engine remembers what it read last time, in order,
and the values it saw. After an edit, only cells that transitively read a
changed cell are looked at. Such a cell is evaluated again if one of its reads
now gives a different value; reads are checked in the order they were made, so a
branch that is no longer taken is never followed. Cycles are found with Tarjan's
algorithm while the cells are being brought up to date.
"""

from .errors import CYCLE
from .evaluate import evaluate


class Engine:
    def __init__(self, names, funcs):
        self.names = names
        self.funcs = funcs
        self.formulas = {}  # cell -> parsed formula
        self.values = {}  # cell -> value; empty cells are absent
        self.reads = {}  # formula cell -> [(cell, value seen)]
        self.readers = {}  # cell -> formula cells that read it

    def _drop_reads(self, cell):
        for dep, _ in self.reads.pop(cell, ()):
            self.readers[dep].discard(cell)

    def set_literal(self, cell, value):
        self.formulas.pop(cell, None)
        self._drop_reads(cell)
        if value is None:
            self.values.pop(cell, None)
        else:
            self.values[cell] = value

    def set_formula(self, cell, node):
        self.formulas[cell] = node

    def recalculate(self, changed, forced):
        """changed: cells whose content was edited. forced: formula cells that
        must be evaluated whatever they read."""
        affected = set()
        todo = list(changed) + list(forced)
        while todo:
            cell = todo.pop()
            if cell in affected:
                continue
            affected.add(cell)
            todo.extend(self.readers.get(cell, ()))
        self._pending = {c for c in affected if c in self.formulas}
        self._forced = set(forced)
        self._index = {}
        self._low = {}
        self._stack = []
        self._on_stack = set()
        for cell in sorted(self._pending):
            if cell in self._pending:
                self._run(cell)

    def _run(self, root):
        """Drives the visit of root and of every cell it leads to."""
        work = [self._visit(root)]
        send = None
        while work:
            try:
                dep = work[-1].send(send)
            except StopIteration:
                work.pop()
                send = None
                continue
            work.append(self._visit(dep))
            send = None

    def _fetch(self, cell, dep):
        """The value of dep as read by cell, bringing dep up to date first."""
        if dep in self._pending and dep not in self._index:
            yield dep
        if dep in self._on_stack:
            self._low[cell] = min(self._low[cell], self._low[dep])
            return CYCLE
        return self.values.get(dep)

    def _visit(self, cell):
        if cell in self._index:
            return
        self._index[cell] = self._low[cell] = len(self._index)
        self._stack.append(cell)
        self._on_stack.add(cell)

        old = self.reads.get(cell)
        stale = (
            old is None
            or cell in self._forced
            or self.values.get(cell) == CYCLE
        )
        if not stale:
            for dep, seen in old:
                now = yield from self._fetch(cell, dep)
                if now != seen or dep in self._on_stack:
                    stale = True
                    break

        value = None
        if stale:
            read = {}
            gen = evaluate(self.formulas[cell], self.names, self.funcs)
            send = None
            while True:
                try:
                    dep = gen.send(send)
                except StopIteration as done:
                    value = done.value
                    break
                send = yield from self._fetch(cell, dep)
                read[dep] = send
            self._drop_reads(cell)
            self.reads[cell] = list(read.items())
            for dep in read:
                self.readers.setdefault(dep, set()).add(cell)
            self.values[cell] = value

        if self._low[cell] == self._index[cell]:
            component = []
            while True:
                member = self._stack.pop()
                self._on_stack.discard(member)
                self._pending.discard(member)
                component.append(member)
                if member == cell:
                    break
            if len(component) > 1 or any(d == cell for d, _ in self.reads[cell]):
                for member in component:
                    self.values[member] = CYCLE
