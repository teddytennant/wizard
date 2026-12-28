def overlay(old, edits):
    rows = list(old)
    for lo, hi, price in edits:
        rows = [row for row in rows if row[1] <= lo or row[0] >= hi]
        if price is not None:
            rows.append((lo, hi, price))
    return tuple(sorted(rows))
