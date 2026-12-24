import unittest
import zlib

from sealog import Reader, recover
from sealog.varint import encode_uvarint as uv


def rec(type_, seq, body=b""):
    data = bytes([type_]) + uv(seq) + body
    data += zlib.crc32(data).to_bytes(4, "little")
    data = data.replace(b"\x7d", b"\x7d\x5d").replace(b"\x7e", b"\x7d\x5e")
    return b"\x7e" + data + b"\x7e"


SESSION = rec(1, 0, uv(1) + b"\x02")


class V2(unittest.TestCase):
    def test_put(self):
        log = SESSION + rec(2, 1, uv(7) + b"k") + rec(0x10, 2, uv(0) + uv(7) + b"v~}")
        r = recover(log)
        self.assertEqual(r.state, {b"k": (b"v~}", True)})
        self.assertEqual((r.damaged, r.discarded, r.rejected), ([], [], 0))

    def test_commit_bytewise(self):
        log = (SESSION + rec(2, 1, uv(7) + b"k") + rec(0x20, 2, uv(5))
               + rec(0x12, 3, uv(5) + uv(7) + uv(3)) + rec(0x21, 4, uv(5) + uv(1)))
        reader = Reader()
        for i in range(len(log)):
            reader.feed(log[i:i + 1])
        self.assertEqual(reader.close().state, {b"k": (b"-2", True)})

    def test_torn_tail(self):
        r = recover(SESSION + b"\x10\x01")
        self.assertEqual(r.damaged, [(len(SESSION), len(SESSION) + 2)])


if __name__ == "__main__":
    unittest.main()
