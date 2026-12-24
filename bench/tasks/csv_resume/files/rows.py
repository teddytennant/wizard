import csv

def parse(line): return tuple(next(csv.reader([line.decode()], strict=True)))
