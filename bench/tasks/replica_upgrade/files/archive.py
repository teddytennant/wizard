import json


def read(blob):
    actor, rev, notes = json.loads(blob)
    return actor, rev, notes


def write(actor, rev, notes):
    return json.dumps([actor, rev, notes]).encode()
