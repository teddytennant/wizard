def combine(rows):
    seq, key, reset, patch = rows[0]
    result = patch.copy()
    for _, _, clear, updates in rows[1:]:
        result.update(updates)
    return seq, key, reset, result
