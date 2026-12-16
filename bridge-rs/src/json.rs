/// Minimal zero-dependency JSON field extractors & string escaper for WebTecoPad frames.

pub fn escape_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn find_key_value<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let pattern = format!("\"{key}\"");
    let mut search = json;
    while let Some(pos) = search.find(&pattern) {
        let after = &search[pos + pattern.len()..];
        let trimmed = after.trim_start();
        if let Some(rest) = trimmed.strip_prefix(':') {
            return Some(rest.trim_start());
        }
        search = after;
    }
    None
}

pub fn get_str(json: &str, key: &str) -> Option<String> {
    let val = find_key_value(json, key)?;
    let mut chars = val.chars();
    if chars.next()? != '"' {
        return None;
    }
    let mut out = String::new();
    let mut esc = false;
    for ch in chars {
        if esc {
            match ch {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                other => out.push(other),
            }
            esc = false;
        } else if ch == '\\' {
            esc = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

pub fn get_bool(json: &str, key: &str) -> bool {
    match find_key_value(json, key) {
        Some(v) => v.starts_with("true"),
        None => false,
    }
}

pub fn get_usize(json: &str, key: &str) -> Option<usize> {
    let val = find_key_value(json, key)?;
    let end = val.find(|c: char| !c.is_ascii_digit()).unwrap_or(val.len());
    if end == 0 {
        return None;
    }
    val[..end].parse().ok()
}

pub fn get_object<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let val = find_key_value(json, key)?;
    if !val.starts_with('{') {
        return None;
    }
    let mut depth = 0usize;
    let mut in_str = false;
    let mut esc = false;
    for (i, ch) in val.char_indices() {
        if in_str {
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&val[..=i]);
                }
            }
            _ => {}
        }
    }
    None
}
