# sealog, format version 2

A log is a byte string that a writer only ever appends to. A crash can leave a torn
record, storage can damage bytes, and a shipping layer can drop, repeat or
reorder records. The reader recovers as much as it can and says how far it can be
trusted.

## 1. Segments and escaping

The byte `7E` is the delimiter. It never occurs inside a record. A *segment* is a
maximal run of bytes without `7E`. A writer puts `7E` before and after every
record; empty segments mean nothing.

A segment is read when the delimiter after it arrives. A non-empty segment that
is still unterminated when the input ends is damaged.

Inside a segment `7D 5E` stands for the byte `7E` and `7D 5D` for `7D`. A `7D`
followed by anything else, or ending the segment, makes the segment damaged. Any
other byte stands for itself.

A segment longer than 65536 bytes (as stored, before unescaping) is damaged,
whatever it holds. The reader must not hold more than about that much of the input
in memory, however long a run without delimiters gets and however the input is
cut into chunks.

## 2. Records

After unescaping, a segment is

    type:1  seq:uvarint  body  crc:4

`crc` is CRC-32 (the zlib one), little-endian, over all the bytes before it
(type, seq and body, unescaped).

A `uvarint` is unsigned LEB128: at most 5 bytes, value below 2^32, and in its
shortest form (the last byte of a multi-byte encoding is not `00`).

| type | name    | body |
|------|---------|------|
| 01   | SESSION | epoch:uvarint version:1 |
| 02   | NAME    | id:uvarint name (the rest, 1 to 255 bytes) |
| 10   | PUT     | txn:uvarint id:uvarint value (the rest) |
| 11   | APPEND  | txn:uvarint id:uvarint data (the rest) |
| 12   | ADD     | txn:uvarint id:uvarint delta:uvarint |
| 13   | DEL     | txn:uvarint id:uvarint |
| 14   | CLEAR   | txn:uvarint |
| 20   | BEGIN   | txn:uvarint |
| 21   | COMMIT  | txn:uvarint count:uvarint |
| 22   | ABORT   | txn:uvarint |

`delta` is zigzag coded: 0, 1, 2, 3, 4 mean 0, -1, 1, -2, 2. `version` is 2.
BEGIN, COMMIT and ABORT need a nonzero `txn`.

A segment is **damaged** if it is torn or badly escaped (section 1), shorter than
needed, has a wrong CRC, a malformed or oversized uvarint, or, for a type in the
table, a body that does not fit the table exactly (missing fields, left-over
bytes, a name of the wrong length, a zero txn where one is needed, a version
other than 2, or a SESSION whose seq is not 0).

A record that is intact (CRC and seq fine) but whose type is not in the table is
*unknown*. Its body is not interpreted.

## 3. Reading

The reader keeps: the store (key -> value, each key *verified* or not), the
current session epoch, the next expected seq, a name table (id -> key), at most
one open transaction, and a flag `dirty`, which starts false.

Two things can happen to its trust in all this:

- **Doubt**: every key in the store becomes unverified, and `dirty` is set.
- **Loss**: doubt, and also the name table is emptied and the open transaction,
  if any, is discarded.

A damaged segment causes loss. It does not change the expected seq.

### 3.1 Order of checks for an intact record

1. SESSION: if there is no session yet, or its epoch is greater than the current
   one, it starts a session: the open transaction is discarded, the name table
   is emptied, the epoch is taken over and the expected seq becomes 1. The store
   and `dirty` are kept. A SESSION with an epoch that is not greater is ignored.
   Nothing else below applies to SESSION records.
2. If there is no session yet, the record is ignored and causes loss.
3. If seq is below the expected seq, the record is a repeat and is ignored.
4. If seq is above the expected seq, there is a gap, which causes loss.
5. The expected seq becomes seq + 1, and the record is carried out.

### 3.2 Carrying out records

**Unknown types**: if bit `80` of the type is set the record is skipped;
otherwise it causes loss.

**NAME** binds the id to the key, replacing an earlier binding. It takes effect at
once, also while a transaction is open, and stays even if that transaction is
discarded.

**PUT, APPEND, ADD, DEL, CLEAR** are *operations*.

- With txn = 0 an operation is applied at once, whether or not a transaction is
  open.
- With txn equal to the open transaction it is added to that transaction.
- With any other txn it is ignored.

The key is looked up in the name table when the record is read, not later. If the
id is not bound: with txn = 0 the operation is dropped and causes doubt; inside
the open transaction the operation still counts as one of its operations but
*poisons* it.

**BEGIN** discards the open transaction if there is one, and opens `txn`.

**ABORT** closes the open transaction if `txn` matches, without applying it. This
is not a discard. Otherwise it is ignored.

**COMMIT** closes the open transaction if `txn` matches. If `count` equals the
number of operations in it and it is not poisoned, they are applied in order.
Otherwise it is discarded and causes doubt. A COMMIT that does not match an open
transaction causes doubt and leaves any open transaction alone.

### 3.3 Applying operations

- **PUT** sets the value. The key is verified.
- **DEL** removes the key, if present.
- **CLEAR** removes all keys and sets `dirty` back to false.
- **APPEND** adds the data to the end of the value. A missing key is created with
  the data as its value.
- **ADD** treats the value as a decimal integer, an optional `-` followed by one
  or more ASCII digits and nothing else, and stores the sum in shortest form (no
  leading zeros, no `-0`). A missing key counts as 0. If the value is not such
  an integer the operation is *rejected*: the value and its verified state do not
  change, and the rejection is counted.

APPEND and ADD on an existing key leave its verified state as it is. A key they
create is verified only if `dirty` is false, since a lost record may have written
it.

## 4. Result

- `state`: dict from key (`bytes`) to `(value: bytes, verified: bool)`.
- `damaged`: list of `(start, end)` offsets into the whole input, one for each
  damaged segment in order; `end` is exclusive and delimiters are not included.
- `discarded`: txn numbers of discarded transactions, in the order they were
  discarded. A transaction still open when the input ends is discarded (this
  causes no doubt).
- `rejected`: the number of rejected ADDs.

## 5. Cost

Logs run to hundreds of megabytes with millions of keys, and a bad disk can
damage every other record. The time to read a log must be linear in its length;
no single record or damaged segment may cost time that grows with the number of
keys already in the store (CLEAR excepted). `close()` may of course walk the
whole store once.
