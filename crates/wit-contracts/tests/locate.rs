use wit_contracts::ast::{exhaustive, hint_identifier};

#[test]
fn only_literal_identifiers_are_eligible_search_terms() {
    for c in 0..=255u8 {
        let start = c.is_ascii_alphabetic() || c == b'_';
        assert_eq!(hint_identifier(&[c]), start);
        assert_eq!(hint_identifier(&[b'_', c]), start || c.is_ascii_digit());
    }
    assert!(!hint_identifier(b""));
    assert!(hint_identifier(&[b'a'; 128]));
    assert!(!hint_identifier(&[b'a'; 129]));
    for value in ["^test$", "x repo:y/z", "a&b", "A*", "β", "a\nb"] {
        assert!(!hint_identifier(value.as_bytes()));
    }
}

#[test]
fn only_a_complete_walk_of_the_original_scope_can_establish_absence() {
    assert!(exhaustive(true, false));
    assert!(!exhaustive(false, false));
    assert!(!exhaustive(true, true));
    assert!(!exhaustive(false, true));
}
