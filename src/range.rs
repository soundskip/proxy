#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Selection {
    Full,
    Partial { start: u64, len: u64 },
    Unsatisfiable,
}

/// Select one byte range; unsupported or malformed ranges are ignored.
pub fn select(total: u64, range: Option<&str>, if_range: Option<&str>, etag: &str) -> Selection {
    let Some(range) = range else {
        return Selection::Full;
    };
    if let Some(validator) = if_range
        && (!strong_etag(etag) || validator != etag)
    {
        return Selection::Full;
    }
    if range.len() > 1024
        || !range
            .bytes()
            .all(|b| (0x20..=0x7e).contains(&b) || b == b'\t')
    {
        return Selection::Full;
    }
    let Some((unit, value)) = range.trim().split_once('=') else {
        return Selection::Full;
    };
    if !unit.eq_ignore_ascii_case("bytes") || value.contains(',') {
        return Selection::Full;
    }
    let Some((first, last)) = value.trim().split_once('-') else {
        return Selection::Full;
    };
    if first.is_empty() {
        let Some(suffix) = decimal(last) else {
            return Selection::Full;
        };
        if suffix == 0 || total == 0 {
            return Selection::Unsatisfiable;
        }
        let len = suffix.min(total);
        return Selection::Partial {
            start: total - len,
            len,
        };
    }
    let Some(start) = decimal(first) else {
        return Selection::Full;
    };
    let end = if last.is_empty() {
        u64::MAX
    } else if let Some(end) = decimal(last) {
        end
    } else {
        return Selection::Full;
    };
    if start > end {
        return Selection::Full;
    }
    if total == 0 || start >= total {
        return Selection::Unsatisfiable;
    }
    Selection::Partial {
        start,
        len: end.min(total - 1) - start + 1,
    }
}

fn decimal(value: &str) -> Option<u64> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(value.bytes().fold(0_u64, |n, b| {
        n.saturating_mul(10).saturating_add(u64::from(b - b'0'))
    }))
}

fn strong_etag(value: &str) -> bool {
    value.len() >= 2
        && value.starts_with('"')
        && value.ends_with('"')
        && value.as_bytes()[1..value.len() - 1]
            .iter()
            .all(|b| *b == 0x21 || (0x23..=0x7e).contains(b) || *b >= 0x80)
}
