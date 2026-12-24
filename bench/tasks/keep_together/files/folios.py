def paginate(rows, notes, limit, requests):
    # Fill each page, but move a group to a fresh page if we split it.
    answers = []
    for a,b in requests:
        i = cost = 0
        while i < len(rows):
            seen = set()
            height = 0
            j = i
            while j < len(rows):
                h,n,_ = rows[j]
                height += h + (0 if n in seen else notes[n])
                if height > limit:
                    break
                seen.add(n)
                j += 1
            if a < j < b:
                j = a
            if i == j:
                answers.append(None)
                break
            if i <= a < j:
                page = i,j
            cost += rows[j-1][2]
            i = j
        else:
            answers.append((cost,1,*page))
    return answers


if __name__ == '__main__':
    assert paginate([(1,0,1)]*3, [2], 4, [(1,2)]) == [(2,2,0,2)]
