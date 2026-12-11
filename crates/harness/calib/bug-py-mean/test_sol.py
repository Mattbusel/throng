from sol import mean
assert mean([]) == 0.0
assert mean([1, 2]) == 1.5
assert mean([4]) == 4.0
assert abs(mean([1, 2, 2]) - 5 / 3) < 1e-9
print("ok")
