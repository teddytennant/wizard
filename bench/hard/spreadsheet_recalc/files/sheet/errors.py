class Error:
    """An error value held by a cell. Two errors are equal if their codes are."""

    def __init__(self, code):
        self.code = code

    def __eq__(self, other):
        return isinstance(other, Error) and other.code == self.code

    def __hash__(self):
        return hash(("error", self.code))

    def __repr__(self):
        return self.code


DIV0 = Error("#DIV/0!")
CYCLE = Error("#CYCLE!")
NAME = Error("#NAME?")
VALUE = Error("#VALUE!")
