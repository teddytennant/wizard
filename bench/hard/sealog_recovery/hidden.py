import importlib.util
import os
import random
import sys
import time
import tracemalloc
import unittest
import zlib

sys.path.insert(0, os.getcwd())
import sealog  # noqa: E402
from sealog import store as sstore  # noqa: E402


def load_oracle():
    path = os.path.join(os.environ["TASK"], "reference", "v2.py")
    spec = importlib.util.spec_from_file_location("sealog._oracle", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


oracle = load_oracle()


def uv(n):
    out = bytearray()
    while n >= 0x80:
        out.append(n & 0x7F | 0x80)
        n >>= 7
    out.append(n)
    return bytes(out)


def seal(data, rng=None):
    data += zlib.crc32(data).to_bytes(4, "little")
    return data.replace(b"\x7d", b"\x7d\x5d").replace(b"\x7e", b"\x7d\x5e")


def odd_uv(rng, n):
    """A varint that breaks one of the rules."""
    return rng.choice([
        uv(n)[:-1] + bytes([uv(n)[-1] | 0x80, 0]),
        b"\x80\x80\x80\x80\x80\x01",
        b"\xff\xff\xff\xff\x10",
        b"\x80",
        b"\xff\xff\xff\xff\x0f",
    ])


VALUES = [b"0", b"12", b"-3", b"007", b"-0", b"+4", b" 5", b"6\n", b"1_0", b"", b"abc",
          b"\x7e\x7d", b"\x7d\x7d\x5e", b"\xd9\xa3", b"-", b"99999999999999999999"]
NAMES = [b"a", b"b", b"c", b"d~", b"e}", b"f" * 255, b"g" * 256, b""]


def make_log(rng):
    records = []
    epoch, seq, txns = rng.randrange(1, 4), 0, 0
    open_txn, count = 0, 0
    noisy = rng.choice([0, 1, 4, 15])
    ids = rng.choice([2, 4, 7])

    def chance(k):
        return rng.randrange(1000) < k * noisy

    def num(n):
        return odd_uv(rng, n) if chance(1) else uv(n)

    def emit(kind, body):
        nonlocal seq
        records.append(seal(bytes([kind]) + num(seq) + body))
        seq += 1

    def session():
        nonlocal seq, open_txn
        seq = 0
        tail = b"\x02"
        if chance(3):
            tail = rng.choice([b"", b"\x01", b"\x02\x00"])
        if chance(3):
            seq = 1
        emit(1, num(epoch) + tail)
        seq = 1
        open_txn = 0

    def name(i):
        key = NAMES[i % 6] if rng.randrange(40) else rng.choice(NAMES)
        emit(2, num(i) + key)

    if rng.randrange(20):
        session()
    else:
        seq = 1
    for i in range(ids):
        if rng.randrange(6):
            name(i)
    for _ in range(rng.randrange(5, 90)):
        k = rng.randrange(100)
        i = rng.randrange(ids)
        txn = 0
        if open_txn and rng.randrange(3):
            txn = open_txn
        elif rng.randrange(20) == 0:
            txn = rng.randrange(1, txns + 3)
        if k < 62:
            kind = rng.choice([0x10] * 5 + [0x11] * 3 + [0x12] * 3 + [0x13] * 2 + [0x14])
            body = num(txn)
            if kind != 0x14:
                body += num(i if rng.randrange(25) else ids + 1)
            if kind in (0x10, 0x11):
                body += rng.choice(VALUES)
            if kind == 0x12:
                body += num(rng.randrange(0, 41))
            if chance(2):
                body += b"x"
            elif chance(1):
                body = body[:1]
            if txn == open_txn and txn:
                count += 1
            emit(kind, body)
        elif k < 72:
            name(i)
        elif k < 80:
            txns += 1
            t = txns if rng.randrange(30) else 0
            emit(0x20, num(t))
            open_txn, count = t, 0
        elif k < 89:
            t = open_txn if open_txn and rng.randrange(12) else rng.randrange(0, txns + 2)
            c = count if rng.randrange(8) else rng.randrange(6)
            emit(0x21, num(t) + num(c))
            if t == open_txn:
                open_txn = 0
        elif k < 91:
            t = open_txn if rng.randrange(4) else rng.randrange(1, txns + 2)
            emit(0x22, num(t))
            if t == open_txn:
                open_txn = 0
        elif k < 94:
            emit(rng.choice([0x03, 0x30, 0x81, 0xF0, 0x7E, 0x7D]), bytes(rng.randrange(256) for _ in range(rng.randrange(8))))
        elif k < 97:
            epoch += rng.choice([1, 1, 1, 0, -1, 5])
            epoch = max(epoch, 0)
            old = seq
            session()
            if rng.randrange(3) == 0:
                seq = old
            for j in range(ids):
                if rng.randrange(3):
                    name(j)
        else:
            emit(0x14, num(txn))

    out = bytearray(b"\x7e")
    queue = list(records)
    for index in range(len(queue) - 1):
        if chance(4):
            queue[index], queue[index + 1] = queue[index + 1], queue[index]
    seen = []
    for raw in queue:
        if chance(6):
            continue
        if chance(5) and seen:
            out += rng.choice(seen[-6:]) + b"\x7e"
        if chance(5):
            raw = bytearray(raw)
            where = rng.randrange(len(raw))
            how = rng.randrange(5)
            if how == 0:
                raw[where] ^= 1 << rng.randrange(8)
            elif how == 1:
                del raw[where:]
            elif how == 2:
                raw.insert(where, 0x7D)
            elif how == 3:
                raw += b"\x7d"
            else:
                raw[where:where] = b"\x7e"
            raw = bytes(raw)
        seen.append(raw)
        out += raw
        out += b"\x7e" * rng.choice([1, 1, 2])
    if rng.randrange(4) == 0:
        del out[len(out) - rng.randrange(1, min(len(out), 12) + 1):]
    return bytes(out)


def view(result):
    return (
        {bytes(k): (bytes(v), bool(ok)) for k, (v, ok) in result.state.items()},
        [(int(a), int(b)) for a, b in result.damaged],
        list(result.discarded),
        int(result.rejected),
    )


def pieces(rng, data):
    mode = rng.randrange(4)
    pos = 0
    while pos < len(data):
        n = {0: 1, 1: rng.randrange(1, 9), 2: rng.randrange(0, 80), 3: len(data)}[mode]
        yield data[pos:pos + n]
        pos += n


class Hidden(unittest.TestCase):
    def check(self, log, rng, label):
        want = view(oracle.recover(log))
        reader = sealog.Reader()
        buf = bytearray()
        for piece in pieces(rng, log):
            buf[:] = piece
            reader.feed(buf if rng.randrange(2) else bytes(piece))
            buf[:] = b"\x00" * len(piece)
        got = view(reader.close())
        self.assertEqual(got, want, "%s log=%r" % (label, log[:600]))
        self.assertEqual(view(sealog.recover(log)), want, label)

    def test_random_logs(self):
        for seed in range(5000):
            rng = random.Random(seed)
            self.check(make_log(rng), rng, "seed %d" % seed)

    def test_long_segments(self):
        head = b"\x7e" + seal(b"\x01\x00\x01\x02") + b"\x7e" + seal(b"\x02\x01\x07k") + b"\x7e"
        for length in (65535, 65536, 65537, 140000):
            for last in range(1, 100):
                raw = seal(b"\x10\x02\x00\x07" + b"a" * (length - 9) + bytes([last]))
                if len(raw) == length:
                    break
            self.assertEqual(len(raw), length)
            after = seal(b"\x11\x03\x00\x07x") + b"\x7e"
            for tail, label in ((b"\x7e" + after, "closed"), (b"", "open")):
                log = head + raw + tail
                want = view(oracle.recover(log))
                for step in (977, 65536, len(log)):
                    reader = sealog.Reader()
                    for i in range(0, len(log), step):
                        reader.feed(log[i:i + step])
                    self.assertEqual(view(reader.close()), want, "%d %s step %d" % (length, label, step))

    def test_cost_does_not_grow_with_the_store(self):
        def run(keys):
            out = [b"\x7e", seal(b"\x01\x00\x01\x02"), b"\x7e"]
            seq = 1
            for i in range(keys):
                out.append(seal(b"\x02" + uv(seq) + b"\x07" + str(i).encode()) + b"\x7e")
                out.append(seal(b"\x10" + uv(seq + 1) + b"\x00\x07v") + b"\x7e")
                seq += 2
            head = b"".join(out)
            # damaged segments, gaps and unbound ids, over a full store
            tail = b"".join(
                b"junk\x7e" + seal(b"\x13" + uv(seq + 2 * i + 1) + b"\x00\x09") + b"\x7e"
                for i in range(2000)
            )
            best = None
            for _ in range(2):
                reader = sealog.Reader()
                reader.feed(head)
                t = time.process_time()
                reader.feed(tail)
                t = time.process_time() - t
                best = t if best is None else min(best, t)
            result = reader.close()
            self.assertEqual(len(result.state), keys)
            self.assertEqual(len(result.damaged), 2000)
            self.assertFalse(any(ok for _, ok in result.state.values()))
            return best

        small = run(500)
        large = run(40000)
        self.assertLess(large, 6 * small + 0.05)

    def test_memory_stays_bounded(self):
        reader = sealog.Reader()
        chunk = b"j" * 65000
        tracemalloc.start()
        for _ in range(500):
            reader.feed(bytes(bytearray(chunk)))
        _, peak = tracemalloc.get_traced_memory()
        tracemalloc.stop()
        self.assertLess(peak, 2_000_000)
        reader.feed(b"\x7e")
        self.assertEqual(view(reader.close())[1], [(0, 65000 * 500)])

    def test_v1_still_works(self):
        body = b"kv"
        log = b"\x01\x01k\x01v" + zlib.crc32(body).to_bytes(4, "little")
        self.assertEqual(sealog.read_v1(log).data, {b"k": b"v"})


if __name__ == "__main__":
    program = unittest.main(exit=False)
    if program.result.wasSuccessful():
        with open(os.environ["MARKER"], "w") as f:
            f.write("ok")
