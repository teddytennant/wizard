import json
import sqlite3
from manifest import assign, encode

SCHEMA = """
CREATE TABLE seats(seat TEXT PRIMARY KEY);
CREATE TABLE parties(party TEXT PRIMARY KEY, rev INTEGER NOT NULL);
CREATE TABLE claims(seat TEXT PRIMARY KEY REFERENCES seats, party TEXT REFERENCES parties);
CREATE TABLE receipts(token TEXT PRIMARY KEY, body TEXT NOT NULL, answer TEXT NOT NULL);
"""


def exchange(db, token, rows):
    with db:
        body = encode(rows)
        answer = {p: assign(db,p,v,s) for p,v,s in rows}
        db.execute('INSERT INTO receipts VALUES (?,?,?)', (token, body, json.dumps(answer)))
        return answer


if __name__ == '__main__':
    db = sqlite3.connect(':memory:')
    db.executescript(SCHEMA)
    db.execute("INSERT INTO seats VALUES ('L')")
    assert exchange(db, 'first', iter([('vip',0,('L',))])) == {'vip':1}
