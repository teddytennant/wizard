"""The built-in functions that take a flat list of values.

A value is an int, an Error, or None for an empty cell that came from a range or
a reference. IF, IFERROR and ISERROR are handled by the evaluator, because they
decide what gets read.
"""

from .errors import VALUE, Error


def first_error(values):
    for v in values:
        if isinstance(v, Error):
            return v
    return None


def _numbers(values):
    return [v for v in values if v is not None]


def _sum(values):
    return first_error(values) or sum(_numbers(values))


def _count(values):
    return first_error(values) or len(_numbers(values))


def _min(values):
    return first_error(values) or min(_numbers(values), default=0)


def _max(values):
    return first_error(values) or max(_numbers(values), default=0)


def _abs(values):
    if len(values) != 1:
        return VALUE
    return first_error(values) or abs(values[0] or 0)


BUILTINS = {"SUM": _sum, "COUNT": _count, "MIN": _min, "MAX": _max, "ABS": _abs}
