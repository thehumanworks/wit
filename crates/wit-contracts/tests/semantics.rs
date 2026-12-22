//! Independent, executable oracles for the ordinary Cargo build. These tests
//! exercise the erased implementations, including platform-width edge cases.
use wit_contracts::{ast, lines, mcp, paths, refs, rg, search};

const COUNTS: [usize; 6] = [0, 1, 2, 4, usize::MAX - 1, usize::MAX];

#[test]
fn matching_members_are_exact_nonempty_pairs() {
    let names = ["", "Read", "read", "Reader", "λ", "读取"];
    for owner in names {
        for method in names {
            for declared in names.into_iter().map(Some).chain([None]) {
                for name in names {
                    let expected = declared
                        .filter(|s| !s.is_empty())
                        .zip((!name.is_empty()).then_some(name));
                    assert_eq!(
                        ast::member(owner, method, declared, name),
                        expected == Some((owner, method))
                    );
                }
            }
        }
    }
}

#[test]
fn previews_match_splitting_the_actual_bytes_including_line_terminators() {
    // Exhaust all short strings over text, LF, CR and a multibyte character.
    for length in 0..=6 {
        for mut bits in 0..4usize.pow(length) {
            let text: String = (0..length)
                .map(|_| {
                    let ch = ['x', '\n', '\r', 'λ'][bits % 4];
                    bits /= 4;
                    ch
                })
                .collect();
            let rows: Vec<_> = text.split_inclusive('\n').collect();
            let offsets = lines::offsets(text.as_bytes());
            assert_eq!(offsets.len(), rows.len() + 1);
            for (i, row) in rows.iter().enumerate() {
                assert_eq!(&text[offsets[i]..offsets[i + 1]], *row);
            }
            for n in COUNTS {
                let first = lines::preview(text.as_bytes(), false, n, None);
                let last = lines::preview(text.as_bytes(), true, n, None);
                let suffix = lines::preview(text.as_bytes(), true, 3, Some(n));
                let prefix: String = rows.iter().copied().take(n).collect();
                assert_eq!(&text[first.start..first.stop], prefix);
                let mut bottom = rows.iter().copied().rev().take(n).collect::<Vec<_>>();
                bottom.reverse();
                assert_eq!(&text[last.start..last.stop], bottom.concat());
                let address = n.saturating_sub(1);
                assert_eq!(
                    &text[suffix.start..suffix.stop],
                    rows.iter().skip(address).copied().collect::<String>()
                );
                assert_eq!(suffix.skipped, rows.len().min(address));
            }
        }
    }
}

#[test]
fn read_pages_equal_a_slice_of_the_selected_one_based_line_numbers() {
    for total in 0..=6 {
        for first in COUNTS {
            for last in COUNTS {
                for offset in COUNTS {
                    for limit in COUNTS {
                        let got = lines::read_page(total, first, last, offset, limit);
                        if first == 0 || first > total + 1 || last < first {
                            assert!(got.is_none());
                            continue;
                        }
                        let expected: Vec<_> = (1..=total)
                            .filter(|i| (first..=last).contains(i))
                            .skip(offset)
                            .take(limit)
                            .collect();
                        let (lo, hi) = got.unwrap();
                        assert_eq!((lo..hi).map(|i| i + 1).collect::<Vec<_>>(), expected);
                    }
                }
            }
        }
    }
}

#[test]
fn ranges_keep_repeated_operand_order_and_charge_each_occurrence() {
    let queries = [(4, usize::MAX), (1, 2), (4, 4), (1, 2)];
    let expected = [(3, 6), (0, 2), (3, 4), (0, 2)];
    for budget in 0..=10 {
        match lines::batch(6, &queries, budget) {
            Ok((windows, remaining)) => {
                assert_eq!(windows, expected);
                assert_eq!(remaining + 8, budget);
            }
            Err(lines::BatchError::Limit) => assert!(budget < 8),
            Err(lines::BatchError::Address(_)) => panic!("valid interval rejected"),
        }
    }
    for invalid in [(0, 1), (2, 1), (7, 8)] {
        assert!(matches!(
            lines::batch(6, &[(1, 1), invalid], usize::MAX),
            Err(lines::BatchError::Address(1))
        ));
    }
}

#[test]
fn exhaustive_context_is_the_union_of_permitted_hits_with_no_duplicate_lines() {
    for mask in 0..256 {
        let hits: Vec<usize> = (0..8).filter(|i| mask & (1 << i) != 0).collect();
        for before in COUNTS {
            for after in COUNTS {
                for n in [0, 1, 3, usize::MAX] {
                    let expected: Vec<_> = (0..8)
                        .filter(|&i| {
                            hits.iter().take(n).any(|&hit| {
                                if i <= hit {
                                    hit - i <= before
                                } else {
                                    i - hit <= after
                                }
                            })
                        })
                        .collect();
                    let windows = rg::windows(&hits, 8, n, before, after).unwrap();
                    assert!(windows.windows(2).all(|pair| pair[0].1 < pair[1].0));
                    let actual: Vec<_> = windows.into_iter().flat_map(|(lo, hi)| lo..hi).collect();
                    assert_eq!(actual, expected);
                }
            }
        }
    }
    for bad in [&[1, 1][..], &[2, 1], &[8]] {
        assert!(rg::windows(bad, 8, 3, 1, 1).is_none());
    }
}

#[test]
fn path_components_are_not_string_prefixes() {
    for path in [
        "src",
        "src/λ",
        "src/λ/a.rs",
        "src2/file",
        "λ/一/two",
        "src.rs",
    ] {
        for base in ["", "s", "src", "src/λ", "src2", "λ", "λ/一", "src.rs"] {
            let parts: Vec<_> = path.split('/').collect();
            let scope: Vec<_> = base.split('/').filter(|part| !part.is_empty()).collect();
            let rest = parts.strip_prefix(&scope[..]);
            assert_eq!(
                paths::depth(path.as_bytes(), base.as_bytes()),
                rest.map(<[_]>::len)
            );
            assert_eq!(
                paths::child(path.as_bytes(), base.as_bytes()).map(|(lo, hi)| &path[lo..hi]),
                rest.and_then(|v| v.first().copied())
            );
        }
    }
    assert_eq!(paths::tree_depth(&[5, 10, 15], 0), 3);
    assert_eq!(paths::tree_depth(&[5, 10, 15], 3), 1);
    assert_eq!(paths::tree_depth(&[5, 10, 15], 10), 2);
}

#[test]
fn pins_require_every_digit_and_ignore_only_hexadecimal_case() {
    let id = [b'a'; 40];
    for i in 0..id.len() {
        for byte in u8::MIN..=u8::MAX {
            let mut other = id;
            other[i] = byte;
            assert_eq!(refs::full_sha(&other), byte.is_ascii_hexdigit());
            assert_eq!(refs::same_commit(&id, &other), matches!(byte, b'a' | b'A'));
        }
    }
    assert!(!refs::same_commit(&id[..39], &id[..39]));
    assert!(!refs::reuse(true, true, &id, &id));
    assert!(!refs::reuse(false, false, &id, &id));
    assert!(refs::reuse(false, true, &id, &id));
}

#[test]
fn search_sizes_and_large_mcp_counts_follow_mathematical_bounds() {
    assert!(search::plan(0).is_none());
    for count in (1..=1200).chain([usize::MAX]) {
        let plan = search::plan(count).unwrap();
        assert_eq!(plan.limit, count.min(1000));
        assert_eq!(usize::from(plan.per_page), count.min(100));
        assert_eq!(plan.pages, count.min(1000).div_ceil(100));
    }
    for limit in COUNTS {
        for used in COUNTS {
            let (remaining, near) = mcp::budget(used, limit);
            assert_eq!(remaining, limit.saturating_sub(used));
            assert_eq!(near, used as u128 * 5 >= limit as u128 * 4);
            assert_eq!(
                ast::fits(used, 1, 1, limit),
                used as u128 + 2 <= limit as u128
            );
        }
    }
    assert_eq!(mcp::charge(u32::MAX, u32::MAX), None);
    assert_eq!(
        mcp::merge(true, 1, usize::MAX, usize::MAX, usize::MAX),
        Some(usize::MAX)
    );
    assert_eq!(mcp::merge(false, 1, 3, 2, 5), None);
    assert_eq!(mcp::score(0, 0, 1, usize::MAX), 10);
}

#[test]
fn eviction_deficit_is_exact_even_at_machine_width() {
    use wit_contracts::cache::{Admission, admit_blob};
    for budget in COUNTS {
        for size in COUNTS {
            for used in COUNTS {
                let total = used as u128 + size as u128;
                match admit_blob(used, size, budget) {
                    Admission::TooLarge => assert!(size > budget),
                    Admission::Store(amount) => {
                        assert!(amount <= budget);
                        assert_eq!(amount as u128, total);
                    }
                    Admission::Evict(n) => {
                        assert!(n > 0 && n <= used);
                        assert_eq!(total - n as u128, budget as u128);
                    }
                }
            }
        }
    }
}

#[test]
fn repeats_survive_exactly_when_a_first_hit_count_puts_them_on_the_page() {
    for known in 0..5 {
        for possible in 0..5 {
            for index in COUNTS {
                for offset in COUNTS {
                    for limit in COUNTS {
                        let intersects = (known..=possible).any(|first| {
                            let position = index as u128 + first as u128;
                            (offset as u128..offset as u128 + limit as u128).contains(&position)
                        });
                        assert_eq!(
                            mcp::repeat_in_window(index, known, possible, offset, limit),
                            intersects
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn coverage_and_export_edges_fail_closed() {
    for n in COUNTS {
        for (more, stopped) in [(false, false), (true, false), (false, true), (true, true)] {
            assert_eq!(
                rg::complete(more, stopped, n),
                (more, stopped, n) == (false, false, 0)
            );
            for visited in COUNTS {
                for limit in COUNTS {
                    assert_eq!(
                        ast::follow_export(n, more, stopped, visited, limit),
                        (n, more, stopped) == (1, true, false) && visited < limit
                    );
                }
            }
        }
    }
}

#[test]
fn function_excerpts_retain_the_hit_even_at_line_number_boundaries() {
    for first in [0, 1, 2, usize::MAX - 9] {
        for last in first..=first + 8 {
            for hit in first.saturating_sub(1)..=last + 1 {
                for cap in 0..=10 {
                    let got = ast::function_window(first, last, hit, cap);
                    if first == 0 || hit < first || hit > last || cap == 0 {
                        assert_eq!(got, None);
                    } else {
                        let size = cap.min(last - first + 1);
                        let start = hit.saturating_sub(cap / 2).clamp(first, last - (size - 1));
                        assert_eq!(got, Some((start, start + (size - 1))));
                    }
                }
            }
        }
    }
}

#[test]
fn navigation_preserves_identity_priority_and_boundaries() {
    use wit_contracts::navigation::{self, Role};

    let pin = "abcdef0123456789abcdef0123456789abcdef01";
    for repo in ["owner/repo", "owner/other"] {
        for requested in [
            pin,
            &pin.to_uppercase(),
            &pin[..39],
            "main",
            &"1".repeat(40),
        ] {
            let valid = repo == "owner/repo" && requested.eq_ignore_ascii_case(pin);
            assert_eq!(
                navigation::session_read(repo, "owner/repo", requested.as_bytes(), pin.as_bytes()),
                valid
            );
        }
    }
    assert!(!navigation::session_read("a/b", "a/b", b"main", b"main"));
    let examples = [
        ("", "root"),
        ("rg", "first"),
        ("rg", "second"),
        ("ast query", "query"),
    ];
    for path in ["", "rg", "Rg", "ast", "ast query", "cat"] {
        for end in 0..=examples.len() {
            let entries = &examples[..end];
            assert_eq!(
                navigation::example(path, entries),
                entries.iter().position(|(name, _)| *name == path)
            );
        }
    }
    for total in COUNTS {
        for line in COUNTS {
            for radius in COUNTS {
                for matches in 0..=2 {
                    for agrees in [false, true] {
                        let want =
                            (matches == 1 && agrees && (1..=total).contains(&line)).then(|| {
                                (
                                    (line - 1).saturating_sub(radius),
                                    total.min(line.saturating_add(radius)),
                                )
                            });
                        assert_eq!(
                            navigation::frame(matches, agrees, line, total, radius),
                            want
                        );
                    }
                }
            }
        }
    }
    for bits in 0..16 {
        let [test, setting, guard, check] = [1, 2, 4, 8].map(|mask| bits & mask != 0);
        let (role, strength) = navigation::evidence(test, setting, guard, check);
        let actual = match role {
            Role::Test => "test",
            Role::Setting => "setting",
            Role::Use => "use",
        };
        let expected = if test {
            ("test", check)
        } else if setting {
            ("setting", false)
        } else {
            ("use", guard)
        };
        assert_eq!((actual, strength), (expected.0, u8::from(expected.1)));
    }
}

#[test]
fn build_conditions_match_every_possible_completion_of_unset_tags() {
    let values = [None, Some(true), Some(false)];
    for left in values {
        for right in values {
            for and in [true, false] {
                let mut outcomes = std::collections::BTreeSet::new();
                for a in [false, true] {
                    for b in [false, true] {
                        if left.is_none_or(|x| x == a) && right.is_none_or(|x| x == b) {
                            outcomes.insert(if and { a && b } else { a || b });
                        }
                    }
                }
                let expected = (outcomes.len() == 1).then(|| *outcomes.first().unwrap());
                assert_eq!(
                    wit_contracts::navigation::combine(left, right, and),
                    expected
                );
            }
        }
    }
}

#[test]
fn directory_coverage_and_expansion_respect_both_boundaries() {
    use wit_contracts::navigation::{complete_tree, descend};
    for count in COUNTS {
        for cap in COUNTS {
            assert!(!complete_tree(true, count, cap));
            assert_eq!(complete_tree(false, count, cap), (0..=cap).contains(&count));
            for level in COUNTS {
                for depth in COUNTS {
                    assert!(!descend(false, level, depth, count, cap));
                    let room_for_child = level.checked_add(1).is_some_and(|n| n <= depth)
                        && count.checked_add(1).is_some_and(|n| n <= cap);
                    assert_eq!(descend(true, level, depth, count, cap), room_for_child);
                }
            }
        }
    }
}

#[test]
fn a_pin_requires_exactly_one_matching_row_and_clean_source_evidence() {
    use wit_contracts::navigation::{dependency_pin, locked_row};
    for len in 0..=6 {
        for bits in 0..1usize << len {
            let rows: Vec<_> = (0..len)
                .map(|i| {
                    if bits & (1 << i) != 0 {
                        "0.9.3"
                    } else {
                        "0.8.6"
                    }
                })
                .collect();
            for requested in ["", "0.9.3", "0.8.6", "0.10.1"] {
                let matching: Vec<_> = (0..len)
                    .filter(|&i| requested.is_empty() || rows[i] == requested)
                    .collect();
                assert_eq!(
                    locked_row(&rows, requested),
                    match matching.as_slice() {
                        [only] => Some(*only),
                        _ => None,
                    }
                );
            }
        }
    }
    let rev = "ab".repeat(20);
    let sha = rev.as_bytes();
    assert!(dependency_pin(true, sha, rev.to_uppercase().as_bytes()));
    assert!(!dependency_pin(false, sha, sha));
    assert!(!dependency_pin(true, b"main", b"main"));
    assert!(!dependency_pin(true, sha, "ac".repeat(20).as_bytes()));
    assert!(!dependency_pin(true, sha, &sha[..39]));
}

#[test]
fn a_registry_response_must_agree_on_every_release_field() {
    use wit_contracts::navigation::release_matches;
    let fields = ["demo", "1.2.3", "integrity"];
    for name in ["demo", "other", ""] {
        for version in ["1.2.3", "1.2.4", ""] {
            for digest in ["integrity", "other", ""] {
                assert_eq!(
                    release_matches("demo", "1.2.3", "integrity", name, version, digest),
                    [name, version, digest] == fields
                );
                assert_eq!(
                    release_matches(name, version, digest, name, version, digest),
                    ![name, version, digest].contains(&"")
                );
            }
        }
    }
}

#[test]
fn rg_excerpts_centre_or_split_the_actual_match() {
    for total in 0usize..12 {
        for start in 0..=total + 1 {
            for end in 0..=total + 1 {
                for width in (0..=total + 1).chain(COUNTS) {
                    let got = rg::excerpt(total, start, end, width);
                    if start > end || end > total {
                        assert!(got.is_none());
                    } else if end - start > width {
                        assert_eq!(
                            got,
                            Some((start, start + width / 2, end - width.div_ceil(2), end))
                        );
                    } else {
                        let size = width.min(total);
                        // Choose the window whose centre is nearest the hit's
                        // centre, preferring the later one for odd padding.
                        let lo = (0..=total - size)
                            .rev()
                            .min_by_key(|i| (2 * i + size).abs_diff(start + end))
                            .unwrap();
                        let hi = lo + size;
                        assert_eq!(got, Some((lo, hi, hi, hi)));
                    }
                }
            }
        }
    }
    let n = usize::MAX;
    assert_eq!(rg::excerpt(n, n, n, 8), Some((n - 8, n, n, n)));
    assert_eq!(rg::excerpt(n, 0, n, 8), Some((0, 4, n - 4, n)));
}

#[test]
fn streamed_prefix_is_independent_of_network_packet_boundaries() {
    for text in ["", "x", "\n", "aa\nbbb\n", "λ\r\n🐝\n\nlast", "\rno-lf"] {
        let bytes = text.as_bytes();
        for end in [0, 1, 2, 3, 5, usize::MAX] {
            let expected = text.split_inclusive('\n').take(end).collect::<String>();
            let remaining = end - expected.matches('\n').count();
            for cut in 0..=bytes.len() {
                let (first, left) = lines::chunk(&bytes[..cut], end);
                let (second, left) = lines::chunk(&bytes[cut..], left);
                assert_eq!(
                    [&bytes[..first], &bytes[cut..cut + second]].concat(),
                    expected.as_bytes()
                );
                assert_eq!(left, remaining);
            }
        }
    }
}

#[test]
fn only_explicit_text_reads_can_expand_the_scan_budget() {
    use wit_contracts::cache::{cache_whole, fits_chunk, text_limit};
    const LIMIT: u64 = 16 * 1024 * 1024;
    for paths in COUNTS {
        for file in [true, false] {
            assert_eq!(
                text_limit(paths, file, 512),
                match (paths, file) {
                    (1, true) => LIMIT,
                    _ => 512,
                }
            );
        }
    }
    for size in [0, 17, LIMIT, LIMIT + 1, u64::MAX] {
        for used in [0, 1, 17, LIMIT as usize, usize::MAX] {
            for amount in [0, 1, 16, LIMIT as usize, usize::MAX] {
                let combined = used as u128 + amount as u128;
                assert_eq!(
                    fits_chunk(used, amount, size),
                    size <= LIMIT && combined <= size as u128
                );
                assert_eq!(
                    cache_whole(used, size, amount),
                    u64::try_from(used).ok() == Some(size) && size <= amount as u64
                );
            }
        }
    }
}
