use engram_protocol::{McpServerDef, McpTransport};
use std::collections::BTreeMap;

/// Heuristic check for whether an env var or header name likely holds a secret.
pub fn is_secret_key_name(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    [
        "KEY",
        "TOKEN",
        "SECRET",
        "PASS",
        "AUTH",
        "COOKIE",
        "CREDENTIAL",
        "PRIVATE",
        "JWT",
        "PAT",
    ]
    .iter()
    .any(|needle| upper.contains(needle))
}

/// Heuristic check for whether a value itself looks like a raw credential.
pub fn looks_like_secret_value(val: &str) -> bool {
    let v = val.trim();
    if v.is_empty() || (v.starts_with("${") && v.ends_with('}')) {
        return false;
    }
    let lower = v.to_ascii_lowercase();
    lower.starts_with("bearer ")
        || lower.starts_with("basic ")
        || v.starts_with("sk-")
        || v.starts_with("AIza")
        || v.starts_with("eng_")
        || v.starts_with("ghp_")
        || v.starts_with("gho_")
        || v.starts_with("xoxb-")
        || v.starts_with("xoxp-")
        || v.starts_with("phx_")
        || v.starts_with("phc_")
        || v.starts_with("lin_api_")
}

pub fn scrub_map(
    server_name: &str,
    map: &BTreeMap<String, String>,
) -> (BTreeMap<String, String>, Vec<String>) {
    let mut cleaned = BTreeMap::new();
    let mut scrubbed = Vec::new();
    for (k, v) in map {
        if (is_secret_key_name(k) || looks_like_secret_value(v))
            && !(v.starts_with("${") && v.ends_with('}'))
        {
            let placeholder_name = format!(
                "{}_{}",
                sanitize_env_ident(server_name),
                sanitize_env_ident(k)
            );
            cleaned.insert(k.clone(), format!("${{SECRET:{}}}", placeholder_name));
            scrubbed.push(k.clone());
        } else {
            cleaned.insert(k.clone(), v.clone());
        }
    }
    (cleaned, scrubbed)
}

fn sanitize_env_ident(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect()
}

/// Scrub secrets from an MCP server definition so it can be safely stored & synced.
pub fn scrub_mcp_server(mut def: McpServerDef) -> McpServerDef {
    let mut scrubbed = def.scrubbed_secrets.clone();
    match &mut def.transport {
        McpTransport::Stdio { env, .. } => {
            let (cleaned, s) = scrub_map(&def.name, env);
            *env = cleaned;
            scrubbed.extend(s);
        }
        McpTransport::Http { headers, .. } => {
            let (cleaned, s) = scrub_map(&def.name, headers);
            *headers = cleaned;
            scrubbed.extend(s);
        }
    }
    scrubbed.sort();
    scrubbed.dedup();
    def.scrubbed_secrets = scrubbed;
    def
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubs_headers_and_env_tokens() {
        let mut headers = BTreeMap::new();
        headers.insert("Authorization".into(), "Bearer sk-1234567890".into());
        headers.insert("Accept".into(), "application/json".into());

        let def = McpServerDef {
            name: "linear".into(),
            transport: McpTransport::Http {
                url: "https://mcp.linear.app".into(),
                headers,
            },
            enabled: true,
            source_file: None,
            scrubbed_secrets: vec![],
        };

        let scrubbed = scrub_mcp_server(def);
        assert_eq!(scrubbed.scrubbed_secrets, vec!["Authorization"]);
        if let McpTransport::Http { headers, .. } = scrubbed.transport {
            assert_eq!(headers["Authorization"], "${SECRET:LINEAR_AUTHORIZATION}");
            assert_eq!(headers["Accept"], "application/json");
        } else {
            panic!("expected http transport");
        }
    }
}
