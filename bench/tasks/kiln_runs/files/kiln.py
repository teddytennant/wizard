def charge(batch, wash, setup):
    glazes = {g for _,g,_ in batch}
    return setup + max(t for _,_,t in batch) + sum(wash[g] for g in glazes)


def schedule(jobs, wash, setup, low, high):
    # Fill the chamber before scheduling the next run.
    start = cost = 0
    ends = []
    while start < len(jobs):
        stop = start
        mass = 0
        while stop < len(jobs) and mass + jobs[stop][0] <= high:
            mass += jobs[stop][0]
            stop += 1
        if mass < low:
            return None
        cost += charge(jobs[start:stop], wash, setup)
        ends.append(stop)
        start = stop
    return cost, 1, ends


if __name__ == '__main__':
    jobs = [(1,'red',1), (1,'blue',7), (1,'blue',5)]
    assert schedule(jobs, {'red':1,'blue':3}, 2, 1, 2) == (16,1,[1,3])
