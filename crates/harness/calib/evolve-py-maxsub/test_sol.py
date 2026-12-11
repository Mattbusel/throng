import time
from sol import solve
cases = [([1], 1), ([-2, -1, -3], -1), ([1, -2, 3, 4, -1, 2, -10, 5], 8), ([5, -9, 6, -2, 3], 7)]
score = sum(1 for xs, want in cases if solve(list(xs)) == want) / len(cases)
big = [(-1) ** i * (i % 7 + 1) for i in range(200000)]
t = time.time()
solve(big)
if time.time() - t > 2.0:
    score = 0.0
assert score >= 1.0, "score %.2f" % score
print("ok")
