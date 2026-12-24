from hub import charge


def index(legs, origin, ready, handling):
    quotes = []
    for leg in legs:
        choices = []
        if leg[0] == origin and leg[2] >= ready:
            choices.append((leg[5], 1, None))
        for i, quote in enumerate(quotes):
            fee = charge(legs[i], leg, handling)
            if quote and fee is not None:
                choices.append((quote[0]+fee+leg[5], quote[1]+1, i))
        quotes.append(min(choices, default=None))
    return quotes


if __name__ == '__main__':
    legs = [('B', 'C', 8, 12, 'X', 1), ('A', 'B', 0, 4, 'Y', 3)]
    assert index(legs, 'A', 0, dict.fromkeys('ABC', (2, 10, 5)))[0] == (9, 2, 1)
