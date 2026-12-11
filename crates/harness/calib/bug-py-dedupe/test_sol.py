from sol import dedupe
assert dedupe([]) == []
assert dedupe([3, 1, 3, 2, 1]) == [3, 1, 2]
assert dedupe(["b", "a", "b"]) == ["b", "a"]
assert dedupe([5, 4, 3, 2, 1, 1]) == [5, 4, 3, 2, 1]
print("ok")
