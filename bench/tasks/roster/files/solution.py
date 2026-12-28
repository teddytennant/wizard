def assign(costs):
    result = []
    for row in costs:
        result.append(row.index(min(row)))
    return tuple(result)
