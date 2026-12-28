"""The public face of the package."""

from contextlib import contextmanager

from .engine import Engine
from .functions import BUILTINS
from .history import History
from .parser import names_in, parse
from .refs import CELL, parse_cell


class Sheet:
    def __init__(self):
        self._texts = {}  # cell -> the text it was given
        self._names = {}  # name -> ("ref", cell) or ("range", first, last)
        self._funcs = dict(BUILTINS)
        self._users = {}  # name -> formula cells that mention it
        self._engine = Engine(self._names, self._funcs)
        self._history = History()
        self._batch = None  # (undo entry, {cell: text before}) while batching
        self._changed = set()
        self._forced = set()

    def register(self, name, fn):
        """Adds a function. fn gets the list of argument values, with ranges
        spread out and None for empty cells, and returns a value. It must depend
        only on that list. Register before using the name in a formula."""
        self._funcs[name.upper()] = fn

    def get(self, cell):
        """The value of a cell: an int, an Error, or None if it is empty."""
        parse_cell(cell)
        if self._batch is not None:
            raise RuntimeError("values are not available inside a batch")
        return self._engine.values.get(cell)

    def text(self, cell):
        """What the cell was last set to."""
        parse_cell(cell)
        return self._texts.get(cell, "")

    def set(self, cell, text):
        """Sets a cell to a number, a formula starting with "=", or "" to clear it."""
        parse_cell(cell)
        content = self._compile(text)
        with self.batch():
            before = self._texts.get(cell, "")
            self._batch.append(("cell", cell, before))
            self._write(cell, text, content)

    def define_name(self, name, target):
        """Makes name stand for a cell ("B2") or a range ("A1:A9"); None removes it."""
        if not name.isidentifier() or CELL.match(name):
            raise ValueError(f"not a name: {name!r}")
        parsed = None
        if target is not None:
            parsed = parse(target)
            if parsed[0] not in ("ref", "range"):
                raise ValueError(f"not a cell or range: {target!r}")
        with self.batch():
            self._batch.append(("name", name, self._name_text(name)))
            self._bind(name, parsed)

    def undo(self):
        """Takes back the last edit or batch. Returns False if there is none."""
        if self._batch is not None:
            raise RuntimeError("cannot undo inside a batch")
        entry = self._history.pop()
        if entry is None:
            return False
        for kind, key, before in reversed(entry):
            self._restore(kind, key, before)
        self._settle()
        return True

    @contextmanager
    def batch(self):
        """Applies the edits made inside the block together. If the block raises,
        none of them happen."""
        if self._batch is not None:
            mark = len(self._batch)
            try:
                yield
            except BaseException:
                self._rollback(mark)
                raise
            return
        self._batch = []
        try:
            yield
        except BaseException:
            self._rollback(0)
            self._batch = None
            self._settle()
            raise
        entry, self._batch = self._batch, None
        self._history.push(entry)
        self._settle()

    def _rollback(self, mark):
        while len(self._batch) > mark:
            self._restore(*self._batch.pop())

    def _restore(self, kind, key, before):
        if kind == "cell":
            self._write(key, before, self._compile(before))
        else:
            self._bind(key, parse(before) if before else None)

    def _compile(self, text):
        if text.startswith("="):
            return parse(text[1:])
        return int(text) if text else None

    def _write(self, cell, text, content):
        old = self._engine.formulas.get(cell)
        if old is not None:
            for name in names_in(old):
                self._users[name].discard(cell)
        if text:
            self._texts[cell] = text
        else:
            self._texts.pop(cell, None)
        self._changed.add(cell)
        if isinstance(content, tuple):
            for name in names_in(content):
                self._users.setdefault(name, set()).add(cell)
            self._engine.set_formula(cell, content)
            self._forced.add(cell)
        else:
            self._engine.set_literal(cell, content)
            self._forced.discard(cell)

    def _name_text(self, name):
        target = self._names.get(name)
        if target is None:
            return ""
        return ":".join(target[1:])

    def _bind(self, name, parsed):
        if parsed == self._names.get(name):
            return
        if parsed is None:
            del self._names[name]
        else:
            self._names[name] = parsed
        self._forced.update(self._users.get(name, ()))

    def _settle(self):
        changed, self._changed = self._changed, set()
        forced, self._forced = self._forced, set()
        forced = {c for c in forced if c in self._engine.formulas}
        self._engine.recalculate(changed, forced)
