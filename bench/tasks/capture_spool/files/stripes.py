import struct
import zlib


def encode(records, offset):
    data = bytearray()
    index = bytearray()
    for channel, payload in records:
        index.extend(struct.pack('<BQII', channel, offset, len(payload), zlib.crc32(payload)))
        data.extend(payload)
        offset += len(payload)
    return data, index
