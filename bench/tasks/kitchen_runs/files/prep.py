from stores import runs


def plan(orders, book, pantry):
    schedule = []
    for item, day, n in orders:
        size, life, lead, ingredients = book[item]
        for end, count in runs([(day, n)], pantry.get(item, []), size, life):
            start = end-lead
            schedule.append((start, end, item, count))
            for key, units in ingredients.items():
                schedule.append((start, start, key, units*count))
    return sorted(schedule)


if __name__ == '__main__':
    book = {'bun': (8, 1, 0, {'flour': 3}), 'flour': (5, 7, 0, {})}
    assert plan([('bun', 1, 4)]*2, book, {}) == [(1, 1, 'bun', 1), (1, 1, 'flour', 1)]
