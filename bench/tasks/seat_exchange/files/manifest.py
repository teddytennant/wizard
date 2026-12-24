import json


def encode(rows):
    return json.dumps(list(rows))


def assign(db, party, expected, seats):
    db.execute('DELETE FROM claims WHERE party=?', (party,))
    db.execute('INSERT OR REPLACE INTO parties VALUES (?,?)', (party, expected+1))
    for seat in seats:
        db.execute('INSERT INTO claims VALUES (?,?)', (seat, party))
    return expected+1
