"""python3 -m jobsim < plan.txt"""
import sys

from .parse import parse
from .sim import simulate


def main():
    plan = parse(sys.stdin)
    simulate(plan, sys.stdout)


main()
