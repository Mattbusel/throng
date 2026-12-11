import time
from sol import solve
cases = [(0, 0), (2, 0), (3, 1), (10, 4), (100, 25), (1000, 168)]
score = sum(1 for n, want in cases if solve(n) == want) / len(cases)
t = time.time()
if solve(2000000) != 148933 or time.time() - t > 5.0:
    score = 0.0
assert score >= 1.0, "score %.2f" % score
print("ok")
