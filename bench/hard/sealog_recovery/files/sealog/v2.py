"""Version 2 reader, see FORMAT.md."""


class Reader:
    """Incremental reader: feed() it chunks cut anywhere, then close()."""

    def feed(self, chunk):
        raise NotImplementedError

    def close(self):
        """Finish the input and return a Result."""
        raise NotImplementedError


def recover(data):
    reader = Reader()
    reader.feed(data)
    return reader.close()
