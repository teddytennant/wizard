def timeline(records):
    return sorted(records, key=lambda row: row[0])


def apply(state, record):
    _,key,end,value = record
    if end:
        for k in list(state):
            if key <= k <= end:
                del state[k]
    elif value:
        state[key] = value
    else:
        state.pop(key,None)
