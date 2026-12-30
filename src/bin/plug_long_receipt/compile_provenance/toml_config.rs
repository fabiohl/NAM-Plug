// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Minimal Cargo config TOML parser used to audit compiler and rustflags overrides.

#[derive(Debug, Default)]
pub(super) struct ParsedCargoConfig {
    /// Flattened `(section, key) -> raw value` entries.
    pub(super) entries: Vec<(String, String, TomlValue)>,
}

#[derive(Debug, Clone)]
pub(super) enum TomlValue {
    Str(String),
    Array(Vec<String>),
    Other,
}

fn strip_toml_comment(line: &str) -> Result<&str, String> {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '#' => return Ok(&line[..idx]),
                _ => {}
            }
        }
    }
    if in_double || in_single {
        return Err("unterminated string literal".to_string());
    }
    Ok(line)
}

fn parse_toml_string_array(raw: &str) -> Result<Vec<String>, String> {
    let inner = raw
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .ok_or_else(|| "invalid array syntax".to_string())?;
    let mut out = Vec::new();
    let mut chars = inner.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() || c == ',' {
            chars.next();
            continue;
        }
        if c == '"' || c == '\'' {
            let quote = c;
            chars.next();
            let mut val = String::new();
            let mut escaped = false;
            let mut closed = false;
            for ch in chars.by_ref() {
                if quote == '"' && escaped {
                    val.push(ch);
                    escaped = false;
                } else if quote == '"' && ch == '\\' {
                    escaped = true;
                } else if ch == quote {
                    closed = true;
                    break;
                } else {
                    val.push(ch);
                }
            }
            if !closed {
                return Err("unterminated string in array".to_string());
            }
            out.push(val);
        } else {
            return Err("non-string entry in array".to_string());
        }
    }
    Ok(out)
}

fn parse_toml_quoted_str(raw: &str) -> Option<String> {
    let t = raw.trim();
    if let Some(rest) = t.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        let mut out = String::new();
        let mut escaped = false;
        for ch in rest.chars() {
            if escaped {
                out.push(ch);
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else {
                out.push(ch);
            }
        }
        return Some(out);
    }
    if let Some(rest) = t.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return Some(rest.to_string());
    }
    None
}

pub(super) fn parse_cargo_config(content: &str) -> Result<ParsedCargoConfig, String> {
    let mut parsed = ParsedCargoConfig::default();
    let mut section = String::new();
    let lines: Vec<&str> = content.lines().collect();
    let mut idx = 0;

    while idx < lines.len() {
        let stripped = strip_toml_comment(lines[idx])?.trim();
        idx += 1;
        if stripped.is_empty() {
            continue;
        }
        if stripped.starts_with('[') && stripped.ends_with(']') && !stripped.starts_with("[[") {
            section = stripped[1..stripped.len() - 1].trim().to_string();
            continue;
        }
        let Some((lhs, rhs_start)) = split_toml_kv(stripped) else {
            return Err(format!("unparseable line: {stripped}"));
        };
        let (eff_section, key) = normalize_section_key(&section, lhs.trim());
        let mut rhs = rhs_start.trim().to_string();
        if rhs.starts_with('[') && !rhs.ends_with(']') {
            while !rhs.trim_end().ends_with(']') {
                if idx >= lines.len() {
                    return Err(format!("unterminated array for key '{key}'"));
                }
                let next = strip_toml_comment(lines[idx])?.trim();
                idx += 1;
                if !next.is_empty() {
                    rhs.push(' ');
                    rhs.push_str(next);
                }
            }
        }
        let value = if rhs.starts_with('[') {
            TomlValue::Array(parse_toml_string_array(&rhs)?)
        } else if let Some(s) = parse_toml_quoted_str(&rhs) {
            TomlValue::Str(s)
        } else {
            TomlValue::Other
        };
        parsed.entries.push((eff_section, key, value));
    }
    Ok(parsed)
}

fn split_toml_kv(line: &str) -> Option<(&str, &str)> {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '=' => return Some((&line[..idx], &line[idx + 1..])),
                _ => {}
            }
        }
    }
    None
}

fn normalize_section_key(section: &str, raw_key: &str) -> (String, String) {
    if !section.is_empty() {
        return (section.to_string(), raw_key.to_string());
    }
    if let Some(dot_idx) = last_unquoted_dot(raw_key) {
        (
            raw_key[..dot_idx].trim().to_string(),
            raw_key[dot_idx + 1..].trim().to_string(),
        )
    } else {
        (String::new(), raw_key.to_string())
    }
}

fn last_unquoted_dot(s: &str) -> Option<usize> {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    let mut last = None;
    for (idx, ch) in s.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '.' => last = Some(idx),
                _ => {}
            }
        }
    }
    last
}

pub(super) fn target_section_matches(section: &str, target: &str) -> Result<bool, String> {
    let Some(selector) = section.strip_prefix("target.") else {
        return Ok(false);
    };
    let sel = selector.trim();
    if sel == target || sel == format!("'{target}'") || sel == format!("\"{target}\"") {
        return Ok(true);
    }
    let inner = sel
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .or_else(|| sel.strip_prefix('"').and_then(|s| s.strip_suffix('"')))
        .unwrap_or(sel);
    if inner == "cfg(target_arch = \"x86_64\")" {
        return Ok(target.starts_with("x86_64-"));
    }
    if inner == "cfg(target_arch = \"aarch64\")" {
        return Ok(target.starts_with("aarch64-"));
    }
    if inner == "cfg(target_os = \"linux\")" {
        return Ok(target.contains("-linux-"));
    }
    Err(format!(
        "unsupported target selector in config: [{section}]"
    ))
}
