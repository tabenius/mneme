//! Secret scrubbing for handoffs and bundles: pure text rules.
use regex::Regex;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};

fn pattern(source: &'static str) -> Regex {
    static CACHE: LazyLock<Mutex<HashMap<&'static str, Regex>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    CACHE
        .lock()
        .expect("redaction regex cache")
        .entry(source)
        .or_insert_with(|| Regex::new(source).expect("static redaction pattern"))
        .clone()
}

#[derive(Debug, Clone)]
pub struct Redaction {
    pub redacted: bool,
    pub findings: Vec<String>,
}

pub fn strip_secrets(input: &str) -> (String, Redaction) {
    let mut out = input.to_string();
    let mut findings = Vec::new();
    let mut redacted = false;

    // PEM blocks
    let pem = pattern(
        r"-----BEGIN (?:[A-Z]+ )?PRIVATE KEY-----[\s\S]+?-----END (?:[A-Z]+ )?PRIVATE KEY-----",
    );
    if pem.is_match(&out) {
        out = pem.replace_all(&out, "[REDACTED:PRIVATE_KEY]").to_string();
        findings.push("pem_private_key".into());
        redacted = true;
    }

    // Env var lines
    let env_line = pattern(r"(?m)^([A-Z0-9_]+)=(.*)$");
    out = env_line
        .replace_all(&out, |caps: &regex::Captures| {
            let key = &caps[1];
            let val = &caps[2];
            if is_sensitive_key(key) && !val.trim().is_empty() {
                findings.push(format!("env:{}", key));
                redacted = true;
                format!("{}=[REDACTED:{}]", key, classify_key(key))
            } else {
                caps[0].to_string()
            }
        })
        .to_string();

    // URLs with credentials
    let inline = pattern(
        r#"(?i)(["']?((?:[a-z_][a-z0-9_.-]*)?(?:key|secret|token|password|passwd|pwd|credential|auth|private)[a-z0-9_.-]*)["']?\s*[:=]\s*)(?:"(?:\\.|[^"\\])*"|'[^']*'|Bearer\s+[^\s,;}\]&]+|[^\s,;}\]&]+)"#,
    );
    out = inline
        .replace_all(&out, |caps: &regex::Captures| {
            if is_sensitive_key(&caps[2]) {
                redacted = true;
                findings.push("inline_assignment".into());
                format!("{}\"[REDACTED:SECRET]\"", &caps[1])
            } else {
                caps[0].to_owned()
            }
        })
        .to_string();
    let url_creds = pattern(r"://([^:\s@/]+):([^@\s/]+)@");
    if url_creds.is_match(&out) {
        out = url_creds
            .replace_all(&out, "://[REDACTED]:[REDACTED]@")
            .to_string();
        findings.push("url_credentials".into());
        redacted = true;
    }

    let patterns = [
        (r#"(?i)\bBearer\s+[^\s"'<>]+"#, "bearer"),
        (r"\brbkp_[0-9a-f]{12}_[A-Za-z0-9_-]{43}\b", "rebekah_push"),
        (r"\bsk-(?:ant-|proj-)[A-Za-z0-9_-]{16,}\b", "vendor_key"),
        (r"\bAKIA[0-9A-Z]{16}\b", "aws_access_key"),
        (r"\bghp_[A-Za-z0-9]{36}\b", "github_pat"),
        (
            r"\bgithub_pat_[A-Za-z0-9_]{82}\b",
            "github_pat_fine_grained",
        ),
        (r"\b(sk|rk)_(live|test)_[A-Za-z0-9]{24,}\b", "stripe_key"),
        (r"\bsk-[A-Za-z0-9]{20,}\b", "openai_like_key"),
        (r"\bxox[baprs]-[A-Za-z0-9-]{10,}\b", "slack_token"),
        (
            r"\bSG\.[A-Za-z0-9_-]{22}\.[A-Za-z0-9_-]{43}\b",
            "sendgrid_key",
        ),
        (
            r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b",
            "jwt",
        ),
    ];
    for (re, kind) in patterns {
        let r = pattern(re);
        if r.is_match(&out) {
            out = r
                .replace_all(&out, &format!("[REDACTED:{}]", kind))
                .to_string();
            findings.push(kind.into());
            redacted = true;
        }
    }

    (out, Redaction { redacted, findings })
}

pub fn scrub_mvh(mut mvh: crate::mvh::Mvh) -> anyhow::Result<crate::mvh::Mvh> {
    let mut any_redacted = false;
    let (g, r) = strip_secrets(&mvh.goal);
    mvh.goal = g;
    any_redacted |= r.redacted;
    let (n, r) = strip_secrets(&mvh.next_action);
    mvh.next_action = n;
    any_redacted |= r.redacted;
    let mut new_dec = Vec::new();
    for d in &mvh.decisions {
        let (s, r) = strip_secrets(d);
        new_dec.push(s);
        any_redacted |= r.redacted;
    }
    mvh.decisions = new_dec;
    let mut new_blk = Vec::new();
    for b in &mvh.blockers {
        let (s, r) = strip_secrets(b);
        new_blk.push(s);
        any_redacted |= r.redacted;
    }
    mvh.blockers = new_blk;
    let mut new_h = Vec::new();
    for h in &mvh.hints_for_unknown_agent {
        let (s, r) = strip_secrets(h);
        new_h.push(s);
        any_redacted |= r.redacted;
    }
    mvh.hints_for_unknown_agent = new_h;
    for value in std::iter::once(&mut mvh.worktree)
        .chain(mvh.branch.iter_mut())
        .chain(mvh.open_files.iter_mut())
        .chain(mvh.verify.iter_mut())
        .chain(mvh.refs.iter_mut())
    {
        let (text, result) = strip_secrets(value);
        *value = text;
        any_redacted |= result.redacted;
    }
    mvh.secrets_redacted = any_redacted;
    Ok(mvh)
}

fn is_sensitive_key(k: &str) -> bool {
    let k = k.to_uppercase();
    k.contains("KEY")
        || k.contains("SECRET")
        || k.contains("TOKEN")
        || k.contains("PASSWORD")
        || k.contains("PASSWD")
        || k.contains("PWD")
        || k.contains("CREDENTIAL")
        || k.contains("AUTH")
        || k.contains("PRIVATE")
}

fn classify_key(k: &str) -> &'static str {
    let k = k.to_uppercase();
    if k.contains("AWS") {
        "AWS"
    } else if k.contains("GITHUB") || k.contains("GH_") {
        "GITHUB"
    } else if k.contains("OPENAI") {
        "OPENAI"
    } else if k.contains("STRIPE") {
        "STRIPE"
    } else if k.contains("DATABASE") || k.contains("DB_") {
        "DATABASE"
    } else {
        "SECRET"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn short_and_template_looking_passwords_are_not_exempt() {
        for value in ["pwd", "TEST-password", "the-good-enough-key-of-length-42"] {
            let (s, r) = strip_secrets(&format!("SOME_API_KEY={value}"));
            assert!(r.redacted);
            assert!(!s.contains(value));
        }
        assert!(
            strip_secrets("-----BEGIN PRIVATE KEY-----\nsynthetic\n-----END PRIVATE KEY-----")
                .1
                .redacted
        );
    }
    #[test]
    fn structured_inline_and_vendor_secrets_are_removed() {
        for text in [
            r#"curl --header 'Authorization: Bearer synthetic-private-token'"#,
            r#"{"password":"synthetic-private-token"}"#,
            "settings: api_key='synthetic-private-token'",
            "https://example.invalid/?api_key=synthetic-private-token&x=1",
        ] {
            let (result, report) = strip_secrets(text);
            assert!(report.redacted);
            assert!(!result.contains("synthetic-private-token"));
        }
    }
}
