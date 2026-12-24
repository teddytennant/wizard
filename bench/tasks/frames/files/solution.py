def decode(chunks, limit=4096):
    pending = bytearray()
    for chunk in chunks:
        pending.extend(chunk)
        if len(pending) < 3:
            continue
        length = int.from_bytes(pending[:2], "big")
        if length >= limit:
            raise ValueError("too long")
        if len(pending) >= length + 3:
            payload = pending[2:2 + length]
            if sum(payload) != pending[2 + length]:
                raise ValueError("checksum")
            del pending[:3 + length]
            if payload:
                yield bytes(payload)
