def parse(line):
    key, acct, amount = line.strip().split(',')
    return key, acct, round(float(amount)*100)
