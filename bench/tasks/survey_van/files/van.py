def tour(jobs, east, west, rate):
    # Earliest finish should leave the most room for future work.
    route = []
    total = ready = pos = 0
    for i in sorted(range(len(jobs)), key=lambda i: jobs[i][1]):
        start, end, x, pay = jobs[i]
        miles = abs(x-pos) if route else 0
        if ready + miles*(east if x > pos else west) <= start and pay >= miles*rate:
            total += pay - miles*rate
            route.append(i)
            ready, pos = end, x
    return total, 1, route


if __name__ == '__main__':
    assert tour([(0,2,1,5),(2,5,3,20)], 1,2,1) == (20,1,[1])
