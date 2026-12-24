from parse import parse

def balances(lines):
    return {a:c for _,a,c in map(parse,lines)}
