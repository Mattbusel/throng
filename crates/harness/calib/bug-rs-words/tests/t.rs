use calib::count_words;
#[test]
fn counts() {
    assert_eq!(count_words(""), 0);
    assert_eq!(count_words("one"), 1);
    assert_eq!(count_words("a  b   c"), 3);
    assert_eq!(count_words("  lead and trail  "), 3);
    assert_eq!(count_words("tab\tand\nnewline"), 3);
}
