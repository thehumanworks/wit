pub const FILES: &[(&str, &str)] = &[
    (
        "pkg/rule.py",
        "TRAP = False\n\ndef handle():\n    if TRAP:\n        raise Missing()\n    return 404\n\ndef call():\n    return handle()\n",
    ),
    (
        "tests/test_rule.py",
        "def test_override():\n    rule.TRAP = True\n    with pytest.raises(Missing):\n        rule.call()\n",
    ),
    (
        "platform/a.go",
        "//go:build plan9\n\npackage p\nfunc OpenFile() {}\n",
    ),
    (
        "platform/feature.go",
        "//go:build special && unix\n\npackage p\nfunc OpenFile() {}\n",
    ),
    ("platform/open_test.go", "package p\nfunc OpenFile() {}\n"),
    (
        "platform/open_unix.go",
        "//go:build unix || (js && wasm) || wasip1\n\npackage p\nfunc OpenFile() {}\n",
    ),
    (
        "platform/open_windows.go",
        "package p\nfunc OpenFile() {}\n",
    ),
];

pub const TRACE: &str = "  File \"/home/example/.venv/site-packages/pkg/rule.py\", line 9, in call\n    return handle()\n  File \"/home/example/.venv/site-packages/pkg/rule.py\", line 5, in handle\n    raise Missing()\n";
