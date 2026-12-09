use engram_protocol::{McpServerDef, McpTransport};
use std::collections::BTreeMap;

/// Returns `true` if `val` is a single `${...}` placeholder with no surrounding secret payload.
fn is_single_placeholder(val: &str) -> bool {
    let v = val.trim();
    v.starts_with("${") && v.ends_with('}') && !v[2..v.len() - 1].contains('}')
}

/// Heuristic check for whether an env var or header name likely holds a secret.
/// Splits on `_`/`-`/`.`/whitespace so `PAT` does not false-positive on `PATH` or `PYTHONPATH`.
pub fn is_secret_key_name(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    upper
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .any(|tok| {
            matches!(
                tok,
                "KEY"
                    | "APIKEY"
                    | "TOKEN"
                    | "ACCESSKEY"
                    | "SECRET"
                    | "PASS"
                    | "PASSWORD"
                    | "PASSWD"
                    | "AUTH"
                    | "AUTHORIZATION"
                    | "COOKIE"
                    | "CREDENTIAL"
                    | "CREDENTIALS"
                    | "PRIVATE"
                    | "PRIVATEKEY"
                    | "JWT"
                    | "PAT"
            )
        })
}

fn token_looks_secret(t: &str) -> bool {
    t.starts_with("sk-")
        || t.starts_with("AIza")
        || t.starts_with("eng_")
        || t.starts_with("ghp_")
        || t.starts_with("gho_")
        || t.starts_with("xoxb-")
        || t.starts_with("xoxp-")
        || t.starts_with("phx_")
        || t.starts_with("phc_")
        || t.starts_with("lin_api_")
        || t.starts_with("eyJ")
}

/// Heuristic check for whether a value itself looks like a raw credential.
pub fn looks_like_secret_value(val: &str) -> bool {
    let v = val.trim();
    if v.is_empty() || is_single_placeholder(v) {
        return false;
    }
    let lower = v.to_ascii_lowercase();
    if lower.starts_with("bearer ") || lower.starts_with("basic ") {
        return true;
    }
    v.split_whitespace().any(token_looks_secret)
}

fn scrub_map_in_place(
    server_name: &str,
    map: &mut BTreeMap<String, String>,
    scrubbed: &mut Vec<String>,
) {
    let server_ident = sanitize_env_ident(server_name);
    for (k, v) in map.iter_mut() {
        if (is_secret_key_name(k) || looks_like_secret_value(v)) && !is_single_placeholder(v) {
            let placeholder_name = format!("{server_ident}_{}", sanitize_env_ident(k));
            *v = format!("${{SECRET:{placeholder_name}}}");
            scrubbed.push(k.clone());
        }
    }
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
    let mut scrubbed = std::mem::take(&mut def.scrubbed_secrets);
    match &mut def.transport {
        McpTransport::Stdio { env, args, .. } => {
            scrub_map_in_place(&def.name, env, &mut scrubbed);
            let mut prev_secret_flag = false;
            for arg in args.iter_mut() {
                if let Some((flag, val)) = arg.split_once('=')
                    && (is_secret_key_name(flag) || looks_like_secret_value(val))
                    && !is_single_placeholder(val)
                {
                    let flag_owned = flag.to_string();
                    let next = format!(
                        "{flag_owned}=${{SECRET:{}}}",
                        sanitize_env_ident(&flag_owned)
                    );
                    *arg = next;
                    scrubbed.push(flag_owned);
                    prev_secret_flag = false;
                    continue;
                }
                if (prev_secret_flag || looks_like_secret_value(arg)) && !is_single_placeholder(arg)
                {
                    *arg = "${SECRET:ARG}".into();
                    scrubbed.push("args".into());
                    prev_secret_flag = false;
                    continue;
                }
                prev_secret_flag = arg.starts_with('-') && is_secret_key_name(arg);
            }
        }
        McpTransport::Http { url, headers } => {
            scrub_map_in_place(&def.name, headers, &mut scrubbed);
            if let Ok(mut parsed) = url::Url::parse(url) {
                let mut changed = false;
                if parsed.password().is_some() {
                    let _ = parsed.set_password(Some("REDACTED"));
                    scrubbed.push("url_password".into());
                    changed = true;
                }
                let pairs: Vec<(String, String)> = parsed
                    .query_pairs()
                    .map(|(k, v)| {
                        if (is_secret_key_name(&k) || looks_like_secret_value(&v))
                            && !is_single_placeholder(&v)
                        {
                            changed = true;
                            let ident = sanitize_env_ident(&k);
                            let key_owned = k.into_owned();
                            scrubbed.push(key_owned.clone());
                            (key_owned, format!("${{SECRET:{ident}}}"))
                        } else {
                            (k.into_owned(), v.into_owned())
                        }
                    })
                    .collect();
                if changed {
                    if !pairs.is_empty() {
                        parsed.query_pairs_mut().clear().extend_pairs(pairs);
                    }
                    *url = parsed.into();
                }
            }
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
    fn scrubs_secrets_without_clobbering_path_or_allowing_placeholder_bypass() {
        assert!(!is_secret_key_name("PATH"));
        assert!(!is_secret_key_name("PYTHONPATH"));
        assert!(!is_secret_key_name("MAX_TOKENS"));
        assert!(is_secret_key_name("GITHUB_PAT"));
        assert!(is_secret_key_name("OPENAI_API_KEY"));
        assert!(looks_like_secret_value("${FOO} Bearer sk-live ${BAR}"));
        assert!(!looks_like_secret_value(" ${SECRET:EXISTING} "));

        let mut env = BTreeMap::new();
        env.insert("PATH".into(), "/opt/homebrew/bin:/usr/bin".into());
        env.insert("API_TOKEN".into(), "${FOO} sk-real ${BAR}".into());
        env.insert("SAFE".into(), "${SECRET:ALREADY}".into());
        let def = McpServerDef {
            name: "tool".into(),
            transport: McpTransport::Stdio {
                command: "node".into(),
                args: vec!["--api-key".into(), "sk-secret".into(), "--flag=ok".into()],
                cwd: None,
                env,
            },
            enabled: true,
            source_file: None,
            scrubbed_secrets: vec![],
        };
        let scrubbed = scrub_mcp_server(def);
        let McpTransport::Stdio { env, args, .. } = scrubbed.transport else {
            panic!()
        };
        assert_eq!(env["PATH"], "/opt/homebrew/bin:/usr/bin");
        assert_eq!(env["API_TOKEN"], "${SECRET:TOOL_API_TOKEN}");
        assert_eq!(env["SAFE"], "${SECRET:ALREADY}");
        assert_eq!(args[1], "${SECRET:ARG}");
        assert_eq!(args[2], "--flag=ok");
    }
}
