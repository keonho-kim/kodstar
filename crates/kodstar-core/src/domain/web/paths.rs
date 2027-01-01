// Purpose: Normalize literal URLs and framework parameters into one path grammar.
// Pattern: Functional Core.
// Usage: 웹 추출기와 HTTP resolver가 I/O 없이 호출.
// Related: crates/kodstar-core/src/domain/web/mod.rs.

pub(crate) fn request_path(raw: &str) -> Option<String> {
    if !raw.starts_with('/')
        || raw.starts_with("//")
        || raw.contains(['\\', '\0', '{', '}', '<', '>'])
        || raw.chars().any(char::is_control)
    {
        return None;
    }
    let raw = raw.split(['?', '#']).next()?;
    let mut parts = Vec::new();
    for part in raw.split('/').skip(1) {
        match part {
            "." => {}
            ".." => {
                parts.pop();
            }
            value => parts.push(value),
        }
    }
    let path = format!("/{}", parts.join("/"));
    Some(if path.is_empty() { "/".into() } else { path })
}

pub(crate) fn join(base: &str, suffix: &str) -> Option<String> {
    if !suffix.starts_with('/')
        || suffix.starts_with("//")
        || base.contains(['?', '#', '\\', '\0'])
        || suffix.contains(['?', '#', '\\', '\0'])
    {
        return None;
    }
    if base.is_empty() || base == "/" {
        return Some(suffix.into());
    }
    if suffix == "/" {
        return Some(base.trim_end_matches('/').into());
    }
    Some(format!(
        "{}/{}",
        base.trim_end_matches('/'),
        suffix.trim_start_matches('/')
    ))
}

// Parameter spelling is not part of a route's identity. Keep typed
// restrictions distinct so a numeric route never accepts an arbitrary slug.
pub(crate) fn pattern(raw: &str) -> Option<String> {
    if raw.len() > 4096
        || !raw.starts_with('/')
        || raw.starts_with("//")
        || raw.contains(['\\', '?', '#'])
        || raw.chars().any(char::is_control)
    {
        return None;
    }
    let mut route = String::with_capacity(raw.len());
    let mut parts = raw[1..].split('/').peekable();
    while let Some(s) = parts.next() {
        route.push('/');
        if matches!(s, "*" | "**") && parts.peek().is_none() {
            route.push_str(s);
            continue;
        }
        let argument = s
            .strip_prefix('{')
            .and_then(|v| v.strip_suffix('}'))
            .or_else(|| s.strip_prefix('<').and_then(|v| v.strip_suffix('>')))
            .or_else(|| s.strip_prefix(':'));
        if let Some(a) = argument {
            let (kind, name) = match a.split_once(':') {
                Some((first, last)) if s.starts_with('<') => (first, last),
                Some((first, last)) => (last, first),
                None => ("", a),
            };
            if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                return None;
            }
            route.push_str(match kind {
                "" | "str" | "string" => ":",
                "int" | "long" => ":!int",
                "slug" => ":!slug",
                "uuid" | "guid" => ":!uuid",
                "path" if parts.peek().is_none() => "**",
                _ => return None,
            });
        } else if s.contains(['{', '}', '<', '>', '*', '[', ']']) || matches!(s, "." | "..") {
            return None;
        } else {
            route.push_str(s);
        }
    }
    Some(route)
}

pub(crate) fn route_matches(route: &str, path: &str) -> bool {
    let mut expected = route.split('/');
    let mut actual = path.split('/');
    loop {
        match (expected.next(), actual.next()) {
            (Some("*"), _) => return expected.next().is_none(),
            (Some("**"), Some(v)) => return !v.is_empty() && expected.next().is_none(),
            (Some(a), Some(b)) if a == b => {}
            (Some(a), Some(v)) if a.starts_with(':') && !v.is_empty() => {
                let ok = match a {
                    ":!int" => v.bytes().all(|c| c.is_ascii_digit()),
                    ":!slug" => v
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
                    ":!uuid" => {
                        v.len() == 36
                            && v.bytes().enumerate().all(|(i, c)| {
                                if matches!(i, 8 | 13 | 18 | 23) {
                                    c == b'-'
                                } else {
                                    c.is_ascii_hexdigit()
                                }
                            })
                    }
                    _ => !a.contains(['{', '}', '?', '*', '!']),
                };
                if !ok {
                    return false;
                }
            }
            (None, None) => return true,
            _ => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn url_origins_boundaries_and_static_patterns_remain_distinct() {
        assert_eq!(request_path("/a/../b?x=1#part").as_deref(), Some("/b"));
        assert!(request_path("//example.test/b").is_none());
        assert!(request_path("https://example.test/b").is_none());
        assert!(request_path("relative/b").is_none());
        assert_eq!(join("/api", "/").as_deref(), Some("/api"));
        assert!(route_matches("/users/:id", "/users/7"));
        assert!(!route_matches("/users/:id", "/users/7/edit"));
        assert!(!route_matches("/users", "/users/"));
    }
}
