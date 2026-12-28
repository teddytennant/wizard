import base64


def decode(part):
    header, payload = part.split(b'\r\n\r\n', 1)
    fields = dict(line.split(b': ') for line in header.splitlines())
    if fields[b'Codec'] == b'b64':
        payload = base64.b64decode(payload)
    return fields[b'Name'].decode(), payload.strip()


def encode(name, payload):
    return b'Name: ' + name.encode() + b'\r\nCodec: raw\r\n\r\n' + payload + b'\r\n'
