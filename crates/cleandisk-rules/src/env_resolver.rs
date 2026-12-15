use std::collections::HashMap;

/// Expands `%VAR%` Windows environment variables case-insensitively.
/// Returns `None` if a required environment variable is not defined.
pub fn expand_windows_env(template: &str) -> Option<String> {
    if !template.contains('%') {
        return Some(template.to_string());
    }
    #[cfg(windows)]
    {
        // On Windows `std::env::var` is natively case-insensitive, so look up only the
        // `%VAR%` keys actually referenced in `template` instead of cloning the full env table.
        let mut out = String::with_capacity(template.len() + 32);
        let bytes = template.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                if let Some(rel_end) = template[i + 1..].find('%') {
                    let key = &template[i + 1..i + 1 + rel_end];
                    if !key.is_empty() {
                        let val = std::env::var(key).ok()?;
                        out.push_str(val.trim_end_matches('\\'));
                        i = i + 1 + rel_end + 1;
                        continue;
                    }
                }
            }
            let ch = template[i..].chars().next()?;
            out.push(ch);
            i += ch.len_utf8();
        }
        Some(out)
    }
    #[cfg(not(windows))]
    {
        let env_map: HashMap<String, String> = std::env::vars()
            .map(|(k, v)| (k.to_ascii_uppercase(), v))
            .collect();
        expand_with_map(template, &env_map)
    }
}

pub fn expand_with_map(template: &str, env_map: &HashMap<String, String>) -> Option<String> {
    let mut out = String::with_capacity(template.len() + 32);
    let bytes = template.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'%' {
            if let Some(rel_end) = template[i + 1..].find('%') {
                let key = &template[i + 1..i + 1 + rel_end];
                if !key.is_empty() {
                    let upper = key.to_ascii_uppercase();
                    let val = env_map.get(&upper)?;
                    out.push_str(val.trim_end_matches('\\'));
                    i = i + 1 + rel_end + 1;
                    continue;
                }
            }
        }
        let ch = template[i..].chars().next()?;
        out.push(ch);
        i += ch.len_utf8();
    }

    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_case_insensitive_windows_vars() {
        let mut map = HashMap::new();
        map.insert(
            "LOCALAPPDATA".into(),
            r"C:\Users\alice\AppData\Local".into(),
        );
        map.insert("SYSTEMDRIVE".into(), "C:".into());

        assert_eq!(
            expand_with_map(r"%localappdata%\Temp\DiagOutputDir", &map).as_deref(),
            Some(r"C:\Users\alice\AppData\Local\Temp\DiagOutputDir")
        );
        assert_eq!(
            expand_with_map(r"%SYSTEMDRIVE%\Windows.old", &map).as_deref(),
            Some(r"C:\Windows.old")
        );
        assert!(expand_with_map(r"%MISSING_VAR%\foo", &map).is_none());
    }
}
