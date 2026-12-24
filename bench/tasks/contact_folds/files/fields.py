def parse(body):
    head, text = body.decode().split(':', 1)
    name, *params = head.split(';')
    pairs = tuple(tuple(p.split('=', 1)) for p in params)
    return name.upper(), pairs, tuple(text.split(','))


def format_body(prop):
    name, params, items = prop
    head = name + ''.join(f';{k}={v}' for k, v in params)
    return (head + ':' + ','.join(items)).encode()
