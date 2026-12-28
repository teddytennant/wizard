import unittest
from solution import decode


def frame(data):
    return len(data).to_bytes(2, "big") + data + bytes([sum(data) % 256])


class Frames(unittest.TestCase):
    def test_boundaries(self):
        expected = [b"cat", b"", b"\xff\x02", b"end"]
        wire = b"".join(map(frame, expected))
        for cut in range(len(wire) + 1):
            chunks = iter([wire[:cut], b"", wire[cut:]])
            self.assertEqual(list(decode(chunks)), expected, cut)
        self.assertEqual(list(decode([b"", b""])), [])

    def test_length_and_type(self):
        data = bytes(range(256)) * 16
        chunks = (bytes([b]) for b in frame(data))
        result = list(decode(chunks))
        self.assertEqual(result, [data])
        self.assertIsInstance(result[0], bytes)
        self.assertEqual(list(decode([frame(b"")], limit=0)), [b""])
        larger = data + b"!"
        with self.assertRaises(ValueError):
            list(decode([frame(larger)]))
        self.assertEqual(list(decode([frame(larger)], limit=len(larger))), [larger])

    def test_truncated(self):
        wire = frame(b"abc")
        for end in range(1, len(wire)):
            it = decode([frame(b"ok") + wire[:end], b""])
            self.assertEqual(next(it), b"ok")
            with self.assertRaises(ValueError):
                next(it)

    def test_no_read_ahead(self):
        reads = []
        def chunks():
            reads.append(1)
            yield frame(b"A") + frame(b"B") + b"\x00"
            reads.append(2)
            yield b"\x04"
            self.fail("read past oversized header")

        it = decode(chunks(), limit=3)
        self.assertEqual(reads, [])
        self.assertEqual(next(it), b"A")
        self.assertEqual(next(it), b"B")
        self.assertEqual(reads, [1])
        with self.assertRaises(ValueError):
            next(it)
        self.assertEqual(reads, [1, 2])

    def test_corrupt_frame_after_good_one(self):
        for bad in (b"\x00\x00\x01", b"\x00\x02AB\x00"):
            it = decode([frame(b"first") + bad + frame(b"last")])
            self.assertEqual(next(it), b"first")
            with self.assertRaises(ValueError):
                next(it)


_ran = unittest.main(exit=False).result
assert _ran.testsRun and _ran.wasSuccessful()
open("_passed", "w").close()
