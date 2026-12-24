"""Version 2 reader, see FORMAT.md."""
import re
import zlib

from .store import Result, Store

LIMIT = 65536
OPS = {0x10, 0x11, 0x12, 0x13, 0x14}
INTEGER = re.compile(rb"-?[0-9]+")


class Damaged(Exception):
    pass


def uvarint(buf, pos):
    value = 0
    for i in range(5):
        if pos >= len(buf):
            raise Damaged
        byte = buf[pos]
        pos += 1
        value |= (byte & 0x7F) << (7 * i)
        if byte < 0x80:
            if (i and not byte) or value >= 1 << 32:
                raise Damaged
            return value, pos
    raise Damaged


def unescape(raw):
    parts = bytes(raw).split(b"\x7d")
    out = bytearray(parts[0])
    for part in parts[1:]:
        if not part or part[0] not in (0x5D, 0x5E):
            raise Damaged
        out.append(part[0] ^ 0x20)
        out += part[1:]
    return bytes(out)


def parse(raw):
    data = unescape(raw)
    if len(data) < 6 or int.from_bytes(data[-4:], "little") != zlib.crc32(data[:-4]):
        raise Damaged
    body = data[:-4]
    kind = body[0]
    seq, pos = uvarint(body, 1)

    def num():
        nonlocal pos
        value, pos = uvarint(body, pos)
        return value

    def end():
        if pos != len(body):
            raise Damaged

    if kind == 0x01:
        epoch = num()
        if body[pos:] != b"\x02" or seq != 0:
            raise Damaged
        return kind, seq, (epoch,)
    if kind == 0x02:
        ident = num()
        name = body[pos:]
        if not 1 <= len(name) <= 255:
            raise Damaged
        return kind, seq, (ident, name)
    if kind in (0x10, 0x11):
        txn, ident = num(), num()
        return kind, seq, (txn, ident, body[pos:])
    if kind == 0x12:
        fields = (num(), num(), num())
    elif kind == 0x13:
        fields = (num(), num())
    elif kind in (0x14, 0x20, 0x22):
        fields = (num(),)
    elif kind == 0x21:
        fields = (num(), num())
    else:
        return kind, seq, ()
    end()
    if kind in (0x20, 0x21, 0x22) and fields[0] == 0:
        raise Damaged
    return kind, seq, fields


class Reader:
    """Incremental reader: feed() it chunks cut anywhere, then close()."""

    def __init__(self):
        self.result = Result()
        self.store = Store()
        self.stamps = {}  # key -> generation; verified if it is the current one
        self.gen = 1
        self.epoch = None
        self.expected = 0
        self.names = {}
        self.txn = None
        self.ops = []
        self.poisoned = False
        self.dirty = False
        self.pending = bytearray()
        self.start = 0
        self.offset = 0
        self.length = 0

    def feed(self, chunk):
        chunk = bytes(chunk)
        pos = 0
        while pos < len(chunk):
            cut = chunk.find(b"\x7e", pos)
            stop = len(chunk) if cut < 0 else cut
            self.length += stop - pos
            if self.length <= LIMIT:
                self.pending += chunk[pos:stop]
            else:
                self.pending.clear()
            if cut < 0:
                break
            self._segment(self.offset + cut)
            pos = cut + 1
            self.start = self.offset + pos
        self.offset += len(chunk)

    def close(self):
        if self.length:
            self.result.damaged.append((self.start, self.offset))
            self._loss()
        self._discard()
        self.result.state = {k: (v, self.stamps[k] == self.gen) for k, v in self.store.data.items()}
        return self.result

    def _segment(self, end):
        length, raw = self.length, bytes(self.pending)
        self.length = 0
        self.pending.clear()
        if not length:
            return
        try:
            if length > LIMIT:
                raise Damaged
            record = parse(raw)
        except Damaged:
            self.result.damaged.append((self.start, end))
            self._loss()
            return
        self._record(*record)

    def _doubt(self):
        self.dirty = True
        self.gen += 1

    def _loss(self):
        self._doubt()
        self.names.clear()
        self._discard()

    def _discard(self):
        if self.txn is not None:
            self.result.discarded.append(self.txn)
            self.txn = None

    def _record(self, kind, seq, fields):
        if kind == 0x01:
            if self.epoch is None or fields[0] > self.epoch:
                self._discard()
                self.names.clear()
                self.epoch = fields[0]
                self.expected = 1
            return
        if self.epoch is None:
            self._loss()
            return
        if seq < self.expected:
            return
        if seq > self.expected:
            self._loss()
        self.expected = seq + 1
        if kind == 0x02:
            self.names[fields[0]] = fields[1]
        elif kind in OPS:
            self._operation(kind, fields)
        elif kind == 0x20:
            self._discard()
            self.txn, self.ops, self.poisoned = fields[0], [], False
        elif kind == 0x22:
            if fields[0] == self.txn:
                self.txn = None
        elif kind == 0x21:
            if fields[0] != self.txn:
                self._doubt()
            elif fields[1] != len(self.ops) or self.poisoned:
                self._discard()
                self._doubt()
            else:
                self.txn = None
                for op in self.ops:
                    self._apply(*op)
        elif not kind & 0x80:
            self._loss()

    def _operation(self, kind, fields):
        txn = fields[0]
        if txn and txn != self.txn:
            return
        key = None
        if kind != 0x14:
            key = self.names.get(fields[1])
            if key is None:
                if txn:
                    self.ops.append(None)
                    self.poisoned = True
                else:
                    self._doubt()
                return
        op = (kind, key, fields[2] if len(fields) > 2 else None)
        if txn:
            self.ops.append(op)
        else:
            self._apply(*op)

    def _apply(self, kind, key, arg):
        store, stamps = self.store, self.stamps
        if kind == 0x10:
            store.put(key, arg)
            stamps[key] = self.gen
        elif kind == 0x13:
            store.delete(key)
            stamps.pop(key, None)
        elif kind == 0x14:
            store.clear()
            stamps.clear()
            self.dirty = False
        else:
            old = store.data.get(key)
            if kind == 0x11:
                store.data[key] = (old or b"") + arg
            else:
                if old is not None and not INTEGER.fullmatch(old):
                    self.result.rejected += 1
                    return
                delta = (arg >> 1) ^ -(arg & 1)
                store.data[key] = b"%d" % (int(old or b"0") + delta)
            stamps.setdefault(key, 0 if self.dirty else self.gen)


def recover(data):
    reader = Reader()
    reader.feed(data)
    return reader.close()
