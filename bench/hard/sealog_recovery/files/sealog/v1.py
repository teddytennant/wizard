"""Version 1 logs: length-prefixed PUT and DEL records, no recovery.

    op:1 klen:uvarint key vlen:uvarint value crc:4   (crc over key + value)
"""
import zlib

from .store import Store
from .varint import decode_uvarint

PUT, DEL = 1, 2


def read_v1(buf):
    store = Store()
    pos = 0
    while pos < len(buf):
        op = buf[pos]
        klen, pos = decode_uvarint(buf, pos + 1)
        key, pos = buf[pos:pos + klen], pos + klen
        vlen, pos = decode_uvarint(buf, pos)
        value, pos = buf[pos:pos + vlen], pos + vlen
        if int.from_bytes(buf[pos:pos + 4], "little") != zlib.crc32(key + value):
            raise ValueError("bad crc at %d" % pos)
        pos += 4
        if op == PUT:
            store.put(key, value)
        elif op == DEL:
            store.delete(key)
        else:
            raise ValueError("bad op %d" % op)
    return store
