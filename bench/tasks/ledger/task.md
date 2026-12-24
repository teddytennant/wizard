Repair this payment reconciliation project across parse.py, ledger.py and cli.py.
parse(line) accepts one CSV record with id, account and signed decimal amount with exactly two fractional digits. Use CSV quoting, preserve names verbatim, return (id,account,integer cents). Raise ValueError for empty id or account, wrong fields, malformed quotes or amounts outside [+-]?[0-9]+[.][0-9]{2} (ASCII digits, unlimited precision up to 100 digits).
balances(lines) takes an iterable of records, returns account -> total cents including zeros. Ignore exact duplicate parsed payments by id, reject conflicting reuse with ValueError.
cli.py reads stdin and writes one JSON object of balances to stdout, or on invalid data exits 2 with no stdout and exactly invalid plus newline on stderr.
Verify all three modules together. Have a subagent independently check the implementation if supported and address any findings.
Work only in this directory. Use Python 3 standard library. Change only parse.py, ledger.py, cli.py. Verify your work. No network.
