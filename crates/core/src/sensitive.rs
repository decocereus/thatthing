//! Finds credentials and payment numbers in text an agent is about to save.

/// Prefixes of real credentials, with the shortest length that is still a key and not an ordinary word.
const TOKEN_PREFIXES: &[(&str, usize, &str)] = &[
    ("sk-", 20, "API key"),
    ("sk_live_", 16, "Stripe key"),
    ("sk_test_", 16, "Stripe key"),
    ("rk_live_", 16, "Stripe key"),
    ("whsec_", 20, "webhook secret"),
    ("AIza", 35, "Google API key"),
    ("ya29.", 30, "Google access token"),
    ("AKIA", 20, "AWS access key"),
    ("ASIA", 20, "AWS access key"),
    ("ghp_", 30, "GitHub token"),
    ("gho_", 30, "GitHub token"),
    ("ghu_", 30, "GitHub token"),
    ("ghs_", 30, "GitHub token"),
    ("ghr_", 30, "GitHub token"),
    ("github_pat_", 40, "GitHub token"),
    ("glpat-", 20, "GitLab token"),
    ("xoxb-", 20, "Slack token"),
    ("xoxp-", 20, "Slack token"),
    ("xoxa-", 20, "Slack token"),
    ("xoxs-", 20, "Slack token"),
    ("xapp-", 20, "Slack token"),
    ("eng_mcp_", 32, "That Thing MCP token"),
    ("lin_api_", 30, "Linear API key"),
    ("ntn_", 30, "Notion token"),
    ("phx_", 30, "PostHog key"),
    ("npm_", 30, "npm token"),
    ("hf_", 30, "Hugging Face token"),
    ("dop_v1_", 40, "DigitalOcean token"),
    ("SG.", 50, "SendGrid key"),
];

const SECRET_LABELS: &[&str] = &[
    "password",
    "passwd",
    "passphrase",
    "secret",
    "client secret",
    "client_secret",
    "api key",
    "api_key",
    "apikey",
    "api-key",
    "access key",
    "access_key",
    "access token",
    "access_token",
    "auth token",
    "auth_token",
    "bearer token",
    "private key",
    "token",
];

const ACCOUNT_LABELS: &[&str] = &[
    "account number",
    "account no",
    "acct number",
    "acct no",
    "a/c no",
    "a/c number",
    "bank account",
    "bank a/c",
];

/// Names what each finding is, with at most a few leading characters so the text itself is never repeated.
pub fn find_sensitive(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut add = |kind: &str, value: &str| {
        let start: String = value.chars().take(4).collect();
        let finding = format!("{kind} ({start}…)");
        if !found.contains(&finding) {
            found.push(finding);
        }
    };
    if text.contains("-----BEGIN") && text.contains("PRIVATE KEY") {
        add("private key", "----");
    }
    let mut after_bearer = false;
    for token in text.split(|c: char| c.is_whitespace() || "\"'`,;()<>[]{}=|".contains(c)) {
        let token = token.trim_end_matches(['.', ':', '!', '?']);
        if token.is_empty() {
            continue;
        }
        if let Some(kind) = token_kind(token) {
            add(kind, token);
        } else if after_bearer && token.len() >= 20 && mixes_letters_and_digits(token) {
            add("bearer token", token);
        } else if url_password(token) {
            add("URL with a password", token);
        }
        after_bearer = token.eq_ignore_ascii_case("bearer");
    }
    for line in text.lines() {
        if let Some(value) = labelled_secret(line) {
            add("password or key", value);
        }
        let lower = line.to_lowercase();
        let names_account = ACCOUNT_LABELS.iter().any(|l| lower.contains(l));
        for digits in digit_runs(line) {
            if is_card_number(&digits) {
                add("card number", &digits);
            } else if names_account && (9..=18).contains(&digits.len()) {
                add("bank account number", &digits);
            }
        }
        for iban in ibans(line) {
            add("bank account number", &iban);
        }
    }
    found
}

fn mixes_letters_and_digits(s: &str) -> bool {
    s.bytes().any(|b| b.is_ascii_digit()) && s.bytes().any(|b| b.is_ascii_alphabetic())
}

fn token_kind(raw: &str) -> Option<&'static str> {
    // `key:sk-…` and `…?key=sk-…` still hold a key.
    let token = raw.rsplit([':', '/', '&']).next().unwrap_or(raw);
    let key_chars = token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+' | b'~'));
    if !key_chars || !mixes_letters_and_digits(token) {
        return None;
    }
    if token.starts_with("eyJ") && token.matches('.').count() == 2 && token.len() >= 60 {
        return Some("JWT");
    }
    TOKEN_PREFIXES
        .iter()
        .find(|(prefix, min, _)| token.starts_with(prefix) && token.len() >= *min)
        .map(|(_, _, kind)| *kind)
}

fn url_password(token: &str) -> bool {
    url::Url::parse(token).is_ok_and(|u| u.password().is_some_and(|p| !p.is_empty()))
}

fn labelled_secret(line: &str) -> Option<&str> {
    let (label, value) = line.split_once([':', '='])?;
    let label = label
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase();
    let named = SECRET_LABELS.iter().any(|known| {
        label
            .strip_suffix(known)
            .is_some_and(|rest| !rest.ends_with(char::is_alphanumeric))
    });
    let value = value.trim_matches(|c: char| c.is_whitespace() || "\"'`*".contains(c));
    let looks_secret = value.len() >= 8
        && !value.contains(char::is_whitespace)
        && !value.starts_with("${")
        && !value.contains("://")
        && mixes_letters_and_digits(value);
    (named && looks_secret).then_some(value)
}

/// Digits grouped with single spaces or dashes count as one number. Digits inside a longer word or URL don't count.
fn digit_runs(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let joins = |c: char| c.is_alphanumeric() || matches!(c, '/' | '_' | '.' | '=' | '+' | '$');
    let mut runs = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        let mut digits = String::new();
        while i < chars.len() {
            if chars[i].is_ascii_digit() {
                digits.push(chars[i]);
            } else if !(matches!(chars[i], ' ' | '-')
                && chars.get(i + 1).is_some_and(char::is_ascii_digit))
            {
                break;
            }
            i += 1;
        }
        let before_ok = start == 0 || !joins(chars[start - 1]);
        let after_ok = chars.get(i).is_none_or(|c| {
            !joins(*c) || (*c == '.' && chars.get(i + 1).is_none_or(|n| n.is_whitespace()))
        });
        if before_ok && after_ok {
            runs.push(digits);
        }
    }
    runs
}

fn is_card_number(digits: &str) -> bool {
    let prefix = |n: usize| {
        digits
            .get(..n)
            .and_then(|p| p.parse::<u32>().ok())
            .unwrap_or(0)
    };
    let issuer = match digits.len() {
        13 | 19 => prefix(1) == 4,
        15 => matches!(prefix(2), 34 | 37),
        16 => {
            prefix(1) == 4
                || (51..=55).contains(&prefix(2))
                || (2221..=2720).contains(&prefix(4))
                || matches!(prefix(2), 60 | 65 | 81 | 82)
                || prefix(3) == 508
        }
        _ => false,
    };
    let luhn: u32 = digits
        .bytes()
        .rev()
        .enumerate()
        .map(|(i, b)| {
            let d = u32::from(b - b'0');
            match i % 2 {
                0 => d,
                _ if d > 4 => d * 2 - 9,
                _ => d * 2,
            }
        })
        .sum();
    issuer && luhn.is_multiple_of(10)
}

fn ibans(line: &str) -> Vec<String> {
    let words: Vec<&str> = line
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let mut found = Vec::new();
    for (i, first) in words.iter().enumerate() {
        let b = first.as_bytes();
        if b.len() < 4
            || !b[..2].iter().all(u8::is_ascii_uppercase)
            || !b[2..4].iter().all(u8::is_ascii_digit)
        {
            continue;
        }
        let mut candidate = String::new();
        for word in &words[i..] {
            candidate.push_str(word);
            if candidate.len() > 34 {
                break;
            }
            if candidate.len() >= 15 && iban_checksum_ok(&candidate) {
                found.push(candidate.clone());
                break;
            }
        }
    }
    found
}

fn iban_checksum_ok(iban: &str) -> bool {
    iban[4..]
        .chars()
        .chain(iban[..4].chars())
        .try_fold(0u32, |rem, c| {
            let v = c.to_digit(36)?;
            Some((rem * if v > 9 { 100 } else { 10 } + v) % 97)
        })
        == Some(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_credentials_and_payment_numbers_without_repeating_them() {
        let body = "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8";
        let cases = [
            (format!("my key is sk-proj-{body}."), "API key"),
            (format!("OPENAI_API_KEY=sk-{body}"), "API key"),
            (
                format!("https://x.example/?key=AIza{body}"),
                "Google API key",
            ),
            (
                format!("eng_mcp_{}", "0a".repeat(32)),
                "That Thing MCP token",
            ),
            ("AKIAIOSFODNN7EXAMPLE".into(), "AWS access key"),
            (format!("`ghp_{body}`"), "GitHub token"),
            (format!("Authorization: Bearer {body}"), "bearer token"),
            (format!("eyJhbGciOi1.{body}.{body}"), "JWT"),
            ("-----BEGIN RSA PRIVATE KEY-----\nMII".into(), "private key"),
            ("- **Password:** `hunter2hunter2`".into(), "password or key"),
            ("wifi password = correct9horse".into(), "password or key"),
            (
                "postgres://me:pa55word@db.example/x".into(),
                "URL with a password",
            ),
            ("card 4111 1111 1111 1111, exp 12/30".into(), "card number"),
            ("Amex 378282246310005.".into(), "card number"),
            (
                "IBAN DE89 3704 0044 0532 0130 00".into(),
                "bank account number",
            ),
            (
                "HDFC account number: 50100123456789".into(),
                "bank account number",
            ),
        ];
        for (text, kind) in cases {
            let found = find_sensitive(&text);
            assert!(
                found.iter().any(|f| f.starts_with(kind)),
                "{text:?} gave {found:?}"
            );
            assert!(found.iter().all(|f| !f.contains(body)), "{found:?}");
        }
    }

    #[test]
    fn leaves_ordinary_notes_alone() {
        for text in [
            "Uses scikit via sk-learn-contrib-style names and sk-estic design",
            "Token rotation: every 90 days. Password: stored in 1Password.",
            "password: ${SECRET:DB}",
            "api key: kept in 1Password",
            "https://x.com/someone/status/4111111111111111",
            "https://shop.example/item/378282246310005?ref=1",
            "Called +91 98765 43210 on 2026-12-13 at 10:30",
            "Order 1234 5678 9012 3456 shipped",
            "Capture 01M9QJ0DVSEJSR80E0WEBAVBQB, build 20261213113045",
            "The bearer of this note likes standardization2026notes",
            "Revenue 1000000000 and account growth 12%",
            "commit 6d3522916493888a21e56c31bbac99784b6107d6",
        ] {
            assert_eq!(find_sensitive(text), Vec::<String>::new(), "{text:?}");
        }
    }
}
