# Inputs

All files are ASCII.

## ACCOUNTS

One account per line, fields separated by one or more spaces or tabs:

    key  name  plan  [discount]

- `key` is letters, digits and `_`. A key appears at most once.
- `name` is any run of printable characters without spaces or tabs.
- `plan` is usually `free`, `pro` or `ent`, in any letter case. Other words occur.
- `discount` may be absent. When present it is a percentage: a decimal number, maybe followed by `%`.
- Blank lines occur, and lines whose first character is `#`. Lines end in LF.

## LOG

Each LOG argument is one file; at least one is given. One request per line, fields separated by one or more
spaces or tabs:

    request_id  timestamp  key  method  path  status  bytes  latency_ms

- Lines may start with blanks, may end in LF or CRLF, and the last line of a file may lack its newline.
- Blank lines occur, and comment lines, whose first non-blank character is `#`.
- Truncated lines occur: any number of fields from 1 to 7.
- `request_id` is letters, digits and `-`. The same id can appear again (a client retry), in the same file or
  another, with other fields the same or different.
- `timestamp` is `YYYY-MM-DDTHH:MM:SSZ`.
- `key` may be one that ACCOUNTS does not list.
- `method` is letters, in any case. `path` starts with `/`, has no blanks, and may have a query string.
- `status` is three digits.
- `bytes` and `latency_ms` come from many clients and are not always clean numbers: plain integers, decimals
  such as `12.75` or `.5`, a leading `+`, leading zeros, exponents such as `2e6` or `1.5E3`, a number followed
  by a unit such as `12ms` or `900b`, and `-` or `n/a` when unknown. Values are never negative and never
  larger than 1e12. `inf`, `nan` and hexadecimal do not occur.
