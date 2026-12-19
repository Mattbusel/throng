from seqs.chunk import chunk

def test_hidden_chunk():
    assert chunk([1, 2, 3], 5) == [[1, 2, 3]]
    assert chunk([], 3) == []
    assert chunk(list("abcdefg"), 3) == [["a", "b", "c"], ["d", "e", "f"], ["g"]]
