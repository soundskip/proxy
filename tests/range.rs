use Selection::{Full, Partial, Unsatisfiable};
use soundskip_proxy::range::{Selection, select};

const ETAG: &str = "\"synthetic-digest\"";

#[test]
fn single_ranges() {
    for (header, expected) in [
        ("bytes=0-0", Partial { start: 0, len: 1 }),
        ("bytes=2-5", Partial { start: 2, len: 4 }),
        ("bytes=8-999", Partial { start: 8, len: 2 }),
        ("bytes=3-", Partial { start: 3, len: 7 }),
        ("bytes=-3", Partial { start: 7, len: 3 }),
        ("bytes=-999", Partial { start: 0, len: 10 }),
        ("BYTES=0-1", Partial { start: 0, len: 2 }),
        (" \tbytes=0-1 \t", Partial { start: 0, len: 2 }),
        ("bytes=10-", Unsatisfiable),
        ("bytes=999-1000", Unsatisfiable),
        ("bytes=-0", Unsatisfiable),
    ] {
        assert_eq!(select(10, Some(header), None, ETAG), expected, "{header}");
    }
    assert_eq!(select(10, None, None, ETAG), Full);
    for header in ["bytes=0-0", "bytes=0-", "bytes=-1"] {
        assert_eq!(select(0, Some(header), None, ETAG), Unsatisfiable);
    }
}

#[test]
fn ignore_malformed_or_unsupported_ranges() {
    for header in [
        "",
        "bytes",
        "items=0-1",
        "bytes=",
        "bytes=-",
        "bytes=4-3",
        "bytes=0-1,2-3",
        "bytes=0-1,",
        "bytes=+0-1",
        "bytes=0--1",
        "bytes=0-+1",
        "bytes=0-1-2",
        "bytes=0 -1",
        "bytes=0- 1",
        "bytes=0-1\r\n",
        "bytes=\u{a0}0-1",
        "bytes=0-1\0",
    ] {
        assert_eq!(select(10, Some(header), None, ETAG), Full, "{header:?}");
    }
    assert_eq!(select(10, Some(&"0".repeat(1025)), None, ETAG), Full);
}

#[test]
fn strong_if_range_only() {
    assert_eq!(
        select(10, Some("bytes=2-3"), Some(ETAG), ETAG),
        Partial { start: 2, len: 2 }
    );
    for validator in [
        "W/\"synthetic-digest\"",
        "\"other\"",
        "",
        "Wed, 21 Oct 2015 07:28:00 GMT",
    ] {
        assert_eq!(select(10, Some("bytes=2-3"), Some(validator), ETAG), Full);
        assert_eq!(select(10, Some("bytes=99-"), Some(validator), ETAG), Full);
    }
    for invalid in ["not-quoted", "W/\"weak\"", "\"bad\"quote\"", "\"bad\r\n\""] {
        assert_eq!(select(10, Some("bytes=0-1"), Some(invalid), invalid), Full);
    }
}

#[test]
fn large_decimal_fields_cannot_wrap() {
    let huge = "9".repeat(100);
    assert_eq!(
        select(10, Some(&format!("bytes={huge}-")), None, ETAG),
        Unsatisfiable
    );
    assert_eq!(
        select(10, Some(&format!("bytes=0-{huge}")), None, ETAG),
        Partial { start: 0, len: 10 }
    );
    assert_eq!(
        select(10, Some(&format!("bytes=-{huge}")), None, ETAG),
        Partial { start: 0, len: 10 }
    );
    assert_eq!(
        select(u64::MAX, Some("bytes=0-"), None, ETAG),
        Partial {
            start: 0,
            len: u64::MAX
        }
    );
    assert_eq!(
        select(u64::MAX, Some("bytes=18446744073709551614-"), None, ETAG),
        Partial {
            start: u64::MAX - 1,
            len: 1
        }
    );
    assert_eq!(
        select(u64::MAX, Some("bytes=18446744073709551615-"), None, ETAG),
        Unsatisfiable
    );
}

#[test]
fn partial_selections_stay_within_representation() {
    for total in 0..20 {
        for start in 0..25 {
            for end in 0..25 {
                let header = format!("bytes={start}-{end}");
                if let Partial {
                    start: selected,
                    len,
                } = select(total, Some(&header), None, ETAG)
                {
                    assert!(len > 0 && selected < total && len <= total - selected);
                    assert!(selected == start && start <= end);
                }
            }
        }
    }
}
