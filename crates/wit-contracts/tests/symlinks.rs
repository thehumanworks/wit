use wit_contracts::paths::{follow_link, parent};

#[test]
fn parent_stops_at_the_repository_root() {
    assert_eq!(parent(b""), None);
    for path in ["file", "dir/file", "a/b/c", "λ/名前", "/a", "x//", "a/"] {
        let expected = path.rfind('/').unwrap_or(0);
        assert_eq!(parent(path.as_bytes()), Some(expected));
    }
}

#[test]
fn only_bounded_relative_targets_can_be_followed() {
    for path in ["file", "../file", "./dir/file", "λ/名前"] {
        assert!(follow_link(path.as_bytes(), 0));
        assert!(follow_link(path.as_bytes(), 39));
        assert!(!follow_link(path.as_bytes(), 40));
        assert!(!follow_link(path.as_bytes(), usize::MAX));
    }
    for path in [
        "",
        "/",
        "/etc/passwd",
        r"\absolute",
        "C:/absolute",
        "D:relative",
        "dir\\other",
        "name\0suffix",
        "a\nline",
        "a\rb",
    ] {
        assert!(!follow_link(path.as_bytes(), 0));
    }
    assert!(follow_link(&[b'a'; 4096], 39));
    assert!(!follow_link(&[b'a'; 4097], 0));
}
