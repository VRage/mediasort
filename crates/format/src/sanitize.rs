//! Turning rendered text into a valid, cross-platform file path.

/// Cleans a value produced by a `{…}` block: characters invalid in file names are removed,
/// colons become ` - `. Path separators are kept, so `{'/Season '+s}` can still create folders.
pub fn sanitize_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    // A value that is a path on a drive (`D:\Media`, e.g. `{drive}`) keeps its drive letter.
    let b = value.as_bytes();
    let value = if b.len() >= 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && (b[2] == b'\\' || b[2] == b'/')
    {
        out.push_str(&value[..2]);
        &value[2..]
    } else {
        value
    };
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ':' | '\u{2236}' => {
                out.truncate(out.trim_end().len());
                while chars.peek().is_some_and(|c| c.is_whitespace()) {
                    chars.next();
                }
                out.push_str(" - ");
            }
            '"' => out.push('\''),
            '*' | '?' | '<' | '>' | '|' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

pub(crate) fn is_separator(c: char) -> bool {
    c == '/' || c == '\\'
}

/// Normalizes a rendered path:
/// - keeps a UNC (`\\server`), drive (`F:\`) or root (`/`) prefix,
/// - collapses whitespace and trims every component, also trailing dots (invalid on Windows),
/// - drops empty, `.` and `..` components (no path traversal),
/// - joins everything with `separator`.
pub fn normalize_path(raw: &str, separator: char) -> String {
    let bytes = raw.as_bytes();
    let sep = |b: u8| b == b'/' || b == b'\\';
    let (prefix, rest) = if bytes.len() >= 2 && sep(bytes[0]) && sep(bytes[1]) {
        (format!("{separator}{separator}"), &raw[2..])
    } else if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        if bytes.get(2).copied().is_some_and(sep) {
            (format!("{}{separator}", &raw[..2]), &raw[3..])
        } else {
            (raw[..2].to_string(), &raw[2..])
        }
    } else if bytes.first().copied().is_some_and(sep) {
        (separator.to_string(), &raw[1..])
    } else {
        (String::new(), raw)
    };
    let components: Vec<String> = rest
        .split(is_separator)
        .map(clean_component)
        .filter(|c| !c.is_empty())
        .collect();
    format!("{prefix}{}", components.join(&separator.to_string()))
}

fn clean_component(component: &str) -> String {
    let collapsed = component.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.trim_end_matches('.').trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_removes_invalid_characters() {
        assert_eq!(sanitize_value("What?*<>|"), "What");
        assert_eq!(sanitize_value("a\u{0007}b"), "ab");
        assert_eq!(sanitize_value("Say \"Hi\""), "Say 'Hi'");
    }

    #[test]
    fn sanitize_replaces_colons() {
        assert_eq!(
            sanitize_value("Avatar: The Last Airbender"),
            "Avatar - The Last Airbender"
        );
        assert_eq!(sanitize_value("a : b"), "a - b");
        assert_eq!(sanitize_value("a∶b"), "a - b");
    }

    #[test]
    fn sanitize_keeps_separators() {
        assert_eq!(sanitize_value("/Season 1"), "/Season 1");
    }

    #[test]
    fn normalize_unc_path() {
        assert_eq!(
            normalize_path(r"\\NAS\Movies\Serien/Show/S01", '\\'),
            r"\\NAS\Movies\Serien\Show\S01"
        );
        assert_eq!(normalize_path(r"\\NAS\Movies", '/'), "//NAS/Movies");
    }

    #[test]
    fn normalize_drive_path() {
        assert_eq!(normalize_path("F:/Media/x", '\\'), r"F:\Media\x");
        assert_eq!(normalize_path("F:x", '\\'), "F:x");
    }

    #[test]
    fn normalize_rooted_and_relative_paths() {
        assert_eq!(normalize_path("/share/Movies//a", '/'), "/share/Movies/a");
        assert_eq!(normalize_path("a/b", '/'), "a/b");
        assert_eq!(normalize_path("", '/'), "");
    }

    #[test]
    fn normalize_cleans_components() {
        assert_eq!(
            normalize_path("a/  Show   (2005) /x ", '/'),
            "a/Show (2005)/x"
        );
        assert_eq!(normalize_path("a/Mr. Robot./b", '/'), "a/Mr. Robot/b");
    }

    #[test]
    fn normalize_drops_empty_and_traversal_components() {
        assert_eq!(normalize_path("a//b/./../c", '/'), "a/b/c");
    }
}
