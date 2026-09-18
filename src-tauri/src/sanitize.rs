//! Content sanitisation for anything a model produced that will be persisted
//! or rendered: private keys, credential-shaped key/value pairs, and vaulted
//! secret handles. This lived inside the agentic evidence pipeline until that
//! was removed; nothing about it was ever agentic.

use serde_json::Value;

pub fn sanitize_content(text: &str) -> String {
    let mut lines = Vec::new();
    let mut in_private_key = false;

    for line in text.lines() {
        let trimmed = line.trim();

        if trimmed.starts_with("-----BEGIN") && trimmed.contains("PRIVATE KEY-----") {
            in_private_key = true;
            lines.push("[REDACTED PRIVATE KEY]".to_string());
            continue;
        }
        if in_private_key {
            if trimmed.starts_with("-----END") && trimmed.contains("PRIVATE KEY-----") {
                in_private_key = false;
            }
            continue;
        }

        // Never mangle an already-vaulted F3 secret handle: it carries no raw
        // value, and the keyword pass below would otherwise treat the `secret:`
        // inside `{{secret:ref-...}}` as a key:value and corrupt the handle.
        if line.contains("{{secret:") {
            lines.push(line.to_string());
            continue;
        }
        let line_lower = line.to_ascii_lowercase();
        let mut sanitized_line = line.to_string();

        let secret_keywords = [
            "api_key",
            "api-key",
            "apikey",
            "secret",
            "bearer",
            "password",
            "passwd",
            "auth_key",
            "auth-key",
            "connection_string",
        ];

        let has_keyword = secret_keywords.iter().any(|&kw| line_lower.contains(kw));

        if has_keyword {
            if let Some(pos) = line.find('=') {
                let key = &line[..pos];
                let val = &line[pos + 1..];
                let val_trimmed = val.trim();
                if !val_trimmed.is_empty() && val_trimmed != "\"\"" && val_trimmed != "''" {
                    sanitized_line = format!("{}= [REDACTED_SECRET]", key);
                }
            } else if let Some(pos) = line.find(':') {
                let key = &line[..pos];
                let val = &line[pos + 1..];
                let val_trimmed = val.trim();
                if !val_trimmed.is_empty()
                    && val_trimmed != "\"\""
                    && val_trimmed != "''"
                    && !val_trimmed.starts_with('{')
                {
                    sanitized_line = format!("{}: [REDACTED_SECRET]", key);
                }
            }
        }

        if line_lower.contains("://") && line_lower.contains('@') {
            if let Some(proto_pos) = line.find("://") {
                let proto = &line[..proto_pos + 3];
                let rest = &line[proto_pos + 3..];
                if let Some(at_pos) = rest.find('@') {
                    let credentials = &rest[..at_pos];
                    let host = &rest[at_pos..];
                    // URL userinfo can only appear in the authority, i.e. before
                    // the first `/`, `?`, or `#`. An `@` past any of those (or
                    // past whitespace) is not a credential — e.g. the Google
                    // Fonts query `css2?family=Orbitron:wght@400` must survive.
                    let in_authority = !credentials
                        .chars()
                        .any(|c| matches!(c, '/' | '?' | '#') || c.is_whitespace());
                    if in_authority {
                        if let Some(colon_pos) = credentials.find(':') {
                            let user = &credentials[..colon_pos];
                            let password = &credentials[colon_pos + 1..];
                            if !user.is_empty() && !password.is_empty() {
                                sanitized_line =
                                    format!("{}{}:[REDACTED_PASSWORD]{}", proto, user, host);
                            }
                        }
                    }
                }
            }
        }

        lines.push(sanitized_line);
    }

    lines.join("\n")
}

pub fn sanitize_json_value(value: &mut Value) {
    match value {
        Value::String(s) => {
            *s = sanitize_content(s);
        }
        Value::Array(arr) => {
            for val in arr {
                sanitize_json_value(val);
            }
        }
        Value::Object(obj) => {
            for (key, val) in obj.iter_mut() {
                let key_lower = key.to_ascii_lowercase();
                let secret_keywords = [
                    "api_key",
                    "api-key",
                    "apikey",
                    "secret",
                    "bearer",
                    "password",
                    "passwd",
                    "auth_key",
                    "auth-key",
                    "connection_string",
                ];
                let is_secret_key = secret_keywords.iter().any(|&kw| key_lower.contains(kw));
                if is_secret_key {
                    if let Value::String(s) = val {
                        if !s.trim().is_empty() && s != "\"\"" && s != "''" {
                            *s = "[REDACTED_SECRET]".to_string();
                            continue;
                        }
                    }
                }
                sanitize_json_value(val);
            }
        }
        _ => {}
    }
}
