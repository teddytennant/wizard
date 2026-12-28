import struct, zlib

def frame(tx, moves):
    body = struct.pack('<I', tx)
    for name, delta in moves:
        body += bytes([0,len(name)]) + name + struct.pack('<q',delta)
    return struct.pack('<I',len(body)) + body + struct.pack('<I',zlib.crc32(body))

def replay(f):
    while size := f.read(4):
        data = f.read(int.from_bytes(size,'little'))
        f.read(4)
        yield int.from_bytes(data[:4],'little'), []
