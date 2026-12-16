//! Local privacy filtering and stable placeholder substitution for semantic
//! intelligence payloads.
//!
//! This module never logs raw content, never persists raw placeholder maps,
//! and works entirely locally. It is intentionally conservative: all URLs,
//! absolute paths, emails, secret-like tokens, credential assignments and
//! sensitive environment values are replaced before any payload can leave the
//! machine.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};

pub const REDACTION_VERSION: &str = "1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedactionCategory {
    PrivateKey,
    ApiKey,
    AccessToken,
    Credential,
    EnvSecret,
    Email,
    PersonalIdentifier,
    PrivateUrl,
    Url,
    AbsolutePath,
    RepositoryIdentifier,
}

impl RedactionCategory {
    pub fn key(self) -> &'static str {
        match self {
            RedactionCategory::PrivateKey => "private_key",
            RedactionCategory::ApiKey => "api_key",
            RedactionCategory::AccessToken => "access_token",
            RedactionCategory::Credential => "credential",
            RedactionCategory::EnvSecret => "env_secret",
            RedactionCategory::Email => "email",
            RedactionCategory::PersonalIdentifier => "personal_identifier",
            RedactionCategory::PrivateUrl => "private_url",
            RedactionCategory::Url => "url",
            RedactionCategory::AbsolutePath => "absolute_path",
            RedactionCategory::RepositoryIdentifier => "repository_identifier",
        }
    }

    pub fn placeholder_prefix(self) -> &'static str {
        match self {
            RedactionCategory::PrivateKey => "PRIVATE_KEY",
            RedactionCategory::ApiKey => "API_KEY",
            RedactionCategory::AccessToken => "ACCESS_TOKEN",
            RedactionCategory::Credential => "CREDENTIAL",
            RedactionCategory::EnvSecret => "ENV_SECRET",
            RedactionCategory::Email => "EMAIL",
            RedactionCategory::PersonalIdentifier => "PERSONAL_ID",
            RedactionCategory::PrivateUrl => "PRIVATE_URL",
            RedactionCategory::Url => "URL",
            RedactionCategory::AbsolutePath => "PATH",
            RedactionCategory::RepositoryIdentifier => "REPO_ID",
        }
    }

    pub fn is_high_risk(self) -> bool {
        matches!(
            self,
            RedactionCategory::PrivateKey
                | RedactionCategory::ApiKey
                | RedactionCategory::AccessToken
                | RedactionCategory::Credential
                | RedactionCategory::EnvSecret
                | RedactionCategory::PrivateUrl
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedactionPolicy {
    /// Repository/project-specific terms (project name, git remote, internal
    /// component names) that must not leave the machine.
    #[serde(default)]
    pub sensitive_terms: Vec<String>,
    /// Redact all URLs (default) or only private/credentialed URLs.
    #[serde(default = "default_true")]
    pub redact_all_urls: bool,
    /// Explicit opt-in for automatic submission of payloads that contained
    /// high-risk secrets. Redaction still occurs; this only controls blocking.
    #[serde(default)]
    pub allow_high_risk_submission: bool,
}

fn default_true() -> bool {
    true
}

impl Default for RedactionPolicy {
    fn default() -> Self {
        Self {
            sensitive_terms: Vec::new(),
            redact_all_urls: true,
            allow_high_risk_submission: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedactionReport {
    pub redaction_version: String,
    pub total_replacements: usize,
    pub counts: BTreeMap<String, usize>,
    pub placeholder_count: usize,
    pub high_risk_replacements: usize,
    pub risk_level: String,
    pub blocked_for_automatic: bool,
    pub block_reasons: Vec<String>,
}

impl RedactionReport {
    #[allow(dead_code)] // zero-replacement report constructor kept for API symmetry
    pub fn empty() -> Self {
        Self {
            redaction_version: REDACTION_VERSION.to_string(),
            total_replacements: 0,
            counts: BTreeMap::new(),
            placeholder_count: 0,
            high_risk_replacements: 0,
            risk_level: "low".to_string(),
            blocked_for_automatic: false,
            block_reasons: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
struct Span {
    start: usize,
    end: usize,
    category: RedactionCategory,
}

/// Task-scoped redactor. A single instance must be reused for all strings in a
/// task so repeated occurrences of the same value receive the same placeholder.
pub struct Redactor {
    policy: RedactionPolicy,
    placeholders: HashMap<(RedactionCategory, String), String>,
    next_index: HashMap<RedactionCategory, usize>,
    counts: BTreeMap<RedactionCategory, usize>,
}

impl Redactor {
    pub fn new(policy: RedactionPolicy) -> Self {
        Self {
            policy,
            placeholders: HashMap::new(),
            next_index: HashMap::new(),
            counts: BTreeMap::new(),
        }
    }

    #[allow(dead_code)] // policy accessor kept for callers that need the active policy
    pub fn policy(&self) -> &RedactionPolicy {
        &self.policy
    }

    fn placeholder_for(&mut self, category: RedactionCategory, matched: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(matched.as_bytes());
        let digest = hasher.finalize();
        let hash: String = digest
            .iter()
            .take(12)
            .map(|b| format!("{:02x}", b))
            .collect();
        let key = (category, hash);
        if let Some(existing) = self.placeholders.get(&key) {
            return existing.clone();
        }
        let entry = self.next_index.entry(category).or_insert(0);
        *entry += 1;
        let placeholder = format!("[REDACTED_{}_{}]", category.placeholder_prefix(), *entry);
        self.placeholders.insert(key, placeholder.clone());
        placeholder
    }

    fn apply_spans(&mut self, text: &str, spans: Vec<Span>) -> String {
        if spans.is_empty() {
            return text.to_string();
        }
        let mut ordered = spans;
        ordered.sort_by_key(|s| (s.start, s.end));
        let mut out = String::with_capacity(text.len());
        let mut cursor = 0usize;
        for span in ordered {
            if span.start < cursor || span.end <= span.start || span.end > text.len() {
                continue;
            }
            if !text.is_char_boundary(span.start) || !text.is_char_boundary(span.end) {
                continue;
            }
            out.push_str(&text[cursor..span.start]);
            let matched = &text[span.start..span.end];
            let placeholder = self.placeholder_for(span.category, matched);
            out.push_str(&placeholder);
            *self.counts.entry(span.category).or_insert(0) += 1;
            cursor = span.end;
        }
        out.push_str(&text[cursor..]);
        out
    }

    /// Redact one string, updating stable placeholders and counts.
    pub fn redact(&mut self, text: &str) -> String {
        if text.is_empty() {
            return String::new();
        }
        let mut current = text.to_string();
        current = self.apply_spans(&current, find_private_key_blocks(&current));
        current = self.apply_spans(&current, find_secret_tokens(&current));
        current = self.apply_spans(&current, find_credential_assignments(&current));
        current = self.apply_spans(&current, find_git_remotes(&current));
        current = self.apply_spans(&current, find_urls(&current, self.policy.redact_all_urls));
        current = self.apply_spans(&current, find_emails(&current));
        current = self.apply_spans(&current, find_absolute_paths(&current));
        current = self.apply_spans(&current, find_personal_identifiers(&current));
        current = self.apply_spans(
            &current,
            find_sensitive_terms(&current, &self.policy.sensitive_terms),
        );
        current
    }

    /// Recursively redact all string values in a JSON value. Object keys are
    /// preserved because they are schema/evidence field names.
    pub fn redact_json(&mut self, value: &mut serde_json::Value) {
        match value {
            serde_json::Value::String(s) => {
                let redacted = self.redact(s);
                *s = redacted;
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    self.redact_json(item);
                }
            }
            serde_json::Value::Object(map) => {
                for (_, v) in map.iter_mut() {
                    self.redact_json(v);
                }
            }
            _ => {}
        }
    }

    pub fn report(&self) -> RedactionReport {
        let mut counts = BTreeMap::new();
        let mut high = 0usize;
        let mut reasons = Vec::new();
        let mut total = 0usize;
        for (cat, n) in &self.counts {
            counts.insert(cat.key().to_string(), *n);
            total += *n;
            if cat.is_high_risk() {
                high += *n;
                reasons.push(format!("{} detected and redacted", cat.key()));
            }
        }
        let risk_level = if high > 0 {
            "high"
        } else if total > 0 {
            "medium"
        } else {
            "low"
        };
        let blocked = high > 0 && !self.policy.allow_high_risk_submission;
        RedactionReport {
            redaction_version: REDACTION_VERSION.to_string(),
            total_replacements: total,
            counts,
            placeholder_count: self.placeholders.len(),
            high_risk_replacements: high,
            risk_level: risk_level.to_string(),
            blocked_for_automatic: blocked,
            block_reasons: reasons,
        }
    }
}

#[allow(dead_code)] // exercised by the redaction unit tests
pub fn redact_json_with_policy(
    policy: RedactionPolicy,
    value: &mut serde_json::Value,
) -> RedactionReport {
    let mut redactor = Redactor::new(policy);
    redactor.redact_json(value);
    redactor.report()
}

// ---------------------------------------------------------------------------
// Manual scanners (no regex dependency)
// ---------------------------------------------------------------------------

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || b == b'_'
        || b == b'-'
        || b == b'.'
        || b == b'/'
        || b == b'+'
        || b == b'='
}

fn boundary_before(bytes: &[u8], idx: usize) -> bool {
    idx == 0 || !is_ident_byte(bytes[idx - 1])
}

fn boundary_after(bytes: &[u8], end: usize) -> bool {
    end >= bytes.len() || !is_ident_byte(bytes[end])
}

fn find_ci(haystack_lower: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from >= haystack_lower.len() {
        return None;
    }
    haystack_lower[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

fn find_private_key_blocks(text: &str) -> Vec<Span> {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut spans = Vec::new();
    let mut cursor = 0usize;
    while let Some(start) = find_ci(bytes, b"-----begin", cursor) {
        let window_end = (start + 80).min(bytes.len());
        let window = &bytes[start..window_end];
        if !window
            .windows(b"private key-----".len())
            .any(|w| w == b"private key-----")
        {
            cursor = start + 10;
            continue;
        }
        let end = find_ci(bytes, b"-----end", start + 10)
            .and_then(|e| {
                let marker_end = (e + 80).min(bytes.len());
                if bytes[e..marker_end]
                    .windows(b"private key-----".len())
                    .any(|w| w == b"private key-----")
                {
                    Some(marker_end)
                } else {
                    None
                }
            })
            .unwrap_or(bytes.len());
        spans.push(Span {
            start,
            end,
            category: RedactionCategory::PrivateKey,
        });
        cursor = end.max(start + 1);
    }
    spans
}

fn find_secret_tokens(text: &str) -> Vec<Span> {
    let lower = text.to_ascii_lowercase();
    let bytes = text.as_bytes();
    let lower_bytes = lower.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        // Bearer tokens
        if lower_bytes[i..].starts_with(b"bearer")
            && boundary_before(bytes, i)
            && boundary_after(bytes, i + 6)
        {
            let mut j = i + 6;
            while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t') {
                j += 1;
            }
            let start = j;
            while j < bytes.len() && is_token_byte(bytes[j]) {
                j += 1;
            }
            if j.saturating_sub(start) >= 8 {
                spans.push(Span {
                    start,
                    end: j,
                    category: RedactionCategory::AccessToken,
                });
                i = j;
                continue;
            }
        }
        let prefixes: &[(&[u8], RedactionCategory, usize)] = &[
            (b"sk-", RedactionCategory::ApiKey, 12),
            (b"sk_", RedactionCategory::ApiKey, 12),
            (b"ghp_", RedactionCategory::AccessToken, 12),
            (b"gho_", RedactionCategory::AccessToken, 12),
            (b"github_pat_", RedactionCategory::AccessToken, 12),
            (b"xoxb-", RedactionCategory::AccessToken, 10),
            (b"xoxp-", RedactionCategory::AccessToken, 10),
            (b"xoxa-", RedactionCategory::AccessToken, 10),
            (b"AKIA", RedactionCategory::AccessToken, 12),
            (b"ASIA", RedactionCategory::AccessToken, 12),
        ];
        let mut matched = false;
        for (prefix, cat, min_tail) in prefixes {
            if lower_bytes[i..].starts_with(prefix) && boundary_before(bytes, i) {
                let mut j = i + prefix.len();
                while j < bytes.len() && is_token_byte(bytes[j]) {
                    j += 1;
                }
                if j.saturating_sub(i + prefix.len()) >= *min_tail {
                    spans.push(Span {
                        start: i,
                        end: j,
                        category: *cat,
                    });
                    i = j;
                    matched = true;
                    break;
                }
            }
        }
        if matched {
            continue;
        }
        // JWT-like token
        if lower_bytes[i..].starts_with(b"eyj")
            && boundary_before(bytes, i)
            && bytes.len().saturating_sub(i) >= 30
        {
            let mut j = i;
            let mut dots = 0usize;
            while j < bytes.len()
                && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'_' | b'-' | b'.'))
            {
                if bytes[j] == b'.' {
                    dots += 1;
                }
                j += 1;
            }
            if dots >= 2 && j.saturating_sub(i) >= 30 {
                spans.push(Span {
                    start: i,
                    end: j,
                    category: RedactionCategory::AccessToken,
                });
                i = j;
                continue;
            }
        }
        i += 1;
    }
    spans
}

fn assignment_category(key_lower: &str, line_is_env: bool) -> Option<RedactionCategory> {
    let k = key_lower.trim();
    let contains_any = |needles: &[&str]| needles.iter().any(|n| k.contains(n));
    if contains_any(&["private_key", "private-key", "privatekey"]) {
        return Some(RedactionCategory::PrivateKey);
    }
    if contains_any(&["api_key", "api-key", "apikey"]) {
        return Some(RedactionCategory::ApiKey);
    }
    if contains_any(&[
        "access_token",
        "auth_token",
        "refresh_token",
        "id_token",
        "session_token",
    ]) {
        return Some(RedactionCategory::AccessToken);
    }
    if contains_any(&[
        "password",
        "passwd",
        "client_secret",
        "secret_key",
        "credential",
        "database_url",
        "connection_string",
        "dsn",
    ]) {
        return Some(if line_is_env {
            RedactionCategory::EnvSecret
        } else {
            RedactionCategory::Credential
        });
    }
    if k == "secret"
        || k.ends_with("_secret")
        || k == "token"
        || k.ends_with("_token")
        || k == "auth"
    {
        return Some(if line_is_env {
            RedactionCategory::EnvSecret
        } else {
            RedactionCategory::Credential
        });
    }
    if k == "username" || k == "user" || k == "login" {
        return Some(RedactionCategory::PersonalIdentifier);
    }
    None
}

fn find_credential_assignments(text: &str) -> Vec<Span> {
    let lower = text.to_ascii_lowercase();
    let bytes = text.as_bytes();
    let lower_bytes = lower.as_bytes();
    let keys: &[&str] = &[
        "aws_secret_access_key",
        "database_url",
        "connection_string",
        "client_secret",
        "access_token",
        "refresh_token",
        "session_token",
        "auth_token",
        "private_key",
        "api_key",
        "api-key",
        "apikey",
        "password",
        "passwd",
        "credential",
        "username",
        "secret",
        "token",
        "dsn",
        "user",
        "login",
    ];
    let mut spans = Vec::new();
    let mut i = 0usize;
    while i < lower_bytes.len() {
        if !boundary_before(bytes, i) {
            i += 1;
            continue;
        }
        let mut found_key: Option<(&str, usize)> = None;
        for key in keys {
            let kb = key.as_bytes();
            if lower_bytes[i..].starts_with(kb) && boundary_after(bytes, i + kb.len()) {
                found_key = Some((key, kb.len()));
                break;
            }
        }
        let Some((key, klen)) = found_key else {
            i += 1;
            continue;
        };
        let mut j = i + klen;
        while j < lower_bytes.len() && matches!(bytes[j], b' ' | b'\t') {
            j += 1;
        }
        if j >= bytes.len() || !matches!(bytes[j], b'=' | b':') {
            i += 1;
            continue;
        }
        j += 1;
        while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
            j += 1;
        }
        let quote = if j < bytes.len() && matches!(bytes[j], b'"' | b'\'') {
            let q = bytes[j];
            j += 1;
            Some(q)
        } else {
            None
        };
        let value_start = j;
        while j < bytes.len() {
            let b = bytes[j];
            if let Some(q) = quote {
                if b == q {
                    break;
                }
                if b == b'\n' || b == b'\r' {
                    break;
                }
            } else if b.is_ascii_whitespace()
                || matches!(b, b',' | b';' | b'}' | b')' | b']' | b'<' | b'>')
            {
                break;
            }
            j += 1;
        }
        let value = &text[value_start..j];
        let trimmed = value.trim();
        let placeholder_like = trimmed.starts_with('[') && trimmed.ends_with(']');
        let benign = matches!(
            trimmed,
            "true" | "false" | "null" | "none" | "required" | "string"
        );
        if trimmed.len() >= 6 && !placeholder_like && !benign {
            // Determine whether this looks like an environment file/config line.
            let line_start = text[..i].rfind('\n').map(|p| p + 1).unwrap_or(0);
            let line_prefix = lower[line_start..i].trim();
            let original_key = &text[i..i + klen];
            let key_is_env = original_key
                .chars()
                .all(|c| !c.is_ascii_alphabetic() || c.is_ascii_uppercase())
                && original_key.contains('_');
            let line_is_env = key_is_env || line_prefix.starts_with("export ");
            if let Some(cat) = assignment_category(key, line_is_env) {
                // Do not redact schema/prose examples that are not values.
                spans.push(Span {
                    start: value_start,
                    end: j,
                    category: cat,
                });
                i = j;
                continue;
            }
        }
        i += 1;
    }
    spans
}

fn find_git_remotes(text: &str) -> Vec<Span> {
    let lower = text.to_ascii_lowercase();
    let bytes = text.as_bytes();
    let lower_bytes = lower.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0usize;
    while let Some(pos) = find_ci(lower_bytes, b"git@", i) {
        if !boundary_before(bytes, pos) {
            i = pos + 4;
            continue;
        }
        let mut j = pos + 4;
        while j < bytes.len()
            && !bytes[j].is_ascii_whitespace()
            && !matches!(bytes[j], b'"' | b'\'' | b'`' | b'<' | b'>' | b')' | b']')
        {
            j += 1;
        }
        if j > pos + 4 {
            spans.push(Span {
                start: pos,
                end: j,
                category: RedactionCategory::RepositoryIdentifier,
            });
        }
        i = j.max(pos + 1);
    }
    spans
}

fn looks_private_host(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    if h == "localhost"
        || h.starts_with("127.")
        || h.starts_with("10.")
        || h.starts_with("192.168.")
        || h.starts_with("169.254.")
        || h.ends_with(".local")
        || h.ends_with(".internal")
        || h.ends_with(".lan")
        || h.ends_with(".localhost")
        || h.contains("@")
    {
        return true;
    }
    if let Some(rest) = h.strip_prefix("172.") {
        if let Some(second) = rest.split('.').next().and_then(|s| s.parse::<u8>().ok()) {
            if (16..=31).contains(&second) {
                return true;
            }
        }
    }
    false
}

fn find_urls(text: &str, redact_all: bool) -> Vec<Span> {
    let lower = text.to_ascii_lowercase();
    let bytes = text.as_bytes();
    let lower_bytes = lower.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let scheme_len = if lower_bytes[i..].starts_with(b"https://") {
            8
        } else if lower_bytes[i..].starts_with(b"http://")
            || lower_bytes[i..].starts_with(b"file://")
        {
            7
        } else {
            0
        };
        if scheme_len == 0 || !boundary_before(bytes, i) {
            i += 1;
            continue;
        }
        let mut j = i + scheme_len;
        while j < bytes.len()
            && !bytes[j].is_ascii_whitespace()
            && !matches!(
                bytes[j],
                b'"' | b'\'' | b'`' | b'<' | b'>' | b')' | b']' | b'}'
            )
        {
            j += 1;
        }
        while j > i + scheme_len && matches!(bytes[j - 1], b'.' | b',' | b';' | b':') {
            j -= 1;
        }
        let url = &text[i..j];
        let after_scheme = &url[scheme_len..];
        let host_port = after_scheme.split('/').next().unwrap_or("");
        let host = host_port.split(':').next().unwrap_or("");
        let private = url.to_ascii_lowercase().starts_with("file://") || looks_private_host(host);
        if redact_all || private {
            spans.push(Span {
                start: i,
                end: j,
                category: if private {
                    RedactionCategory::PrivateUrl
                } else {
                    RedactionCategory::Url
                },
            });
        }
        i = j.max(i + 1);
    }
    spans
}

fn find_emails(text: &str) -> Vec<Span> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        // Token boundaries: whitespace or common delimiters.
        let is_delim = |b: u8| {
            b.is_ascii_whitespace()
                || matches!(
                    b,
                    b'"' | b'\''
                        | b'`'
                        | b'<'
                        | b'>'
                        | b'('
                        | b')'
                        | b'['
                        | b']'
                        | b'{'
                        | b'}'
                        | b','
                        | b';'
                )
        };
        if is_delim(bytes[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && !is_delim(bytes[i]) {
            i += 1;
        }
        let token = &text[start..i];
        let trimmed = token.trim_end_matches(['.', ':', '!', '?']);
        if trimmed.to_ascii_lowercase().starts_with("git@") {
            continue;
        }
        if let Some(at) = trimmed.find('@') {
            let local = &trimmed[..at];
            let domain = &trimmed[at + 1..];
            if !local.is_empty()
                && local.len() <= 64
                && domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
                && domain
                    .split('.')
                    .next_back()
                    .map(|t| t.len() >= 2)
                    .unwrap_or(false)
                && local.bytes().all(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-')
                })
                && domain
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
            {
                spans.push(Span {
                    start,
                    end: start + trimmed.len(),
                    category: RedactionCategory::Email,
                });
            }
        }
    }
    spans
}

fn find_absolute_paths(text: &str) -> Vec<Span> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0usize;
    let unix_prefixes: &[&str] = &[
        "/users/",
        "/home/",
        "/root/",
        "/var/",
        "/tmp/",
        "/opt/",
        "/etc/",
        "/mnt/",
        "/private/",
        "/volumes/",
        "/workspace/",
        "/srv/",
    ];
    let path_terminator = |b: u8| {
        b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b'`' | b'<' | b'>' | b'|' | b';')
    };
    while i < bytes.len() {
        // Windows drive path: C:\... or C:/...
        if bytes[i].is_ascii_alphabetic()
            && i + 2 < bytes.len()
            && bytes[i + 1] == b':'
            && (bytes[i + 2] == b'\\' || bytes[i + 2] == b'/')
            && boundary_before(bytes, i)
        {
            let start = i;
            let mut j = i + 3;
            while j < bytes.len() && !path_terminator(bytes[j]) {
                j += 1;
            }
            spans.push(Span {
                start,
                end: j,
                category: RedactionCategory::AbsolutePath,
            });
            i = j;
            continue;
        }
        // UNC path
        if i + 2 < bytes.len() && bytes[i] == b'\\' && bytes[i + 1] == b'\\' {
            let start = i;
            let mut j = i + 2;
            while j < bytes.len() && !path_terminator(bytes[j]) {
                j += 1;
            }
            if j > i + 4 {
                spans.push(Span {
                    start,
                    end: j,
                    category: RedactionCategory::AbsolutePath,
                });
                i = j;
                continue;
            }
        }
        // Unix absolute path with known root prefix
        if bytes[i] == b'/' && boundary_before(bytes, i) {
            let lower = text[i..].to_ascii_lowercase();
            let matched_prefix = unix_prefixes.iter().any(|p| lower.starts_with(p));
            if matched_prefix {
                let start = i;
                let mut j = i + 1;
                while j < bytes.len() && !path_terminator(bytes[j]) {
                    j += 1;
                }
                spans.push(Span {
                    start,
                    end: j,
                    category: RedactionCategory::AbsolutePath,
                });
                i = j;
                continue;
            }
        }
        // Home-relative path
        if bytes[i] == b'~'
            && i + 1 < bytes.len()
            && (bytes[i + 1] == b'/' || bytes[i + 1] == b'\\')
            && boundary_before(bytes, i)
        {
            let start = i;
            let mut j = i + 2;
            while j < bytes.len() && !path_terminator(bytes[j]) {
                j += 1;
            }
            spans.push(Span {
                start,
                end: j,
                category: RedactionCategory::AbsolutePath,
            });
            i = j;
            continue;
        }
        i += 1;
    }
    spans
}

fn find_personal_identifiers(text: &str) -> Vec<Span> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_digit() || (b == b'+' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit())
        {
            if !boundary_before(bytes, i) {
                i += 1;
                continue;
            }
            let start = i;
            let mut j = i;
            let mut digits = 0usize;
            let mut separators = 0usize;
            while j < bytes.len() {
                let c = bytes[j];
                if c.is_ascii_digit() {
                    digits += 1;
                    j += 1;
                } else if matches!(c, b'+' | b'-' | b' ' | b'(' | b')')
                    && j > start
                    && j - start < 24
                {
                    if c != b'+' {
                        separators += 1;
                    }
                    j += 1;
                } else {
                    break;
                }
            }
            // Trim trailing separators/spaces.
            while j > start && !bytes[j - 1].is_ascii_digit() && bytes[j - 1] != b')' {
                j -= 1;
            }
            let is_phone_like = ((10..=15).contains(&digits)
                && (bytes[start] == b'+' || separators > 0))
                || (digits == 9 && separators >= 2 && text[start..j].matches('-').count() == 2);
            if is_phone_like && boundary_after(bytes, j) {
                spans.push(Span {
                    start,
                    end: j,
                    category: RedactionCategory::PersonalIdentifier,
                });
                i = j;
                continue;
            }
            i = start + 1;
            continue;
        }
        i += 1;
    }
    spans
}

fn find_sensitive_terms(text: &str, terms: &[String]) -> Vec<Span> {
    let lower = text.to_ascii_lowercase();
    let bytes = text.as_bytes();
    let lower_bytes = lower.as_bytes();
    let mut spans = Vec::new();
    let mut cleaned: Vec<String> = terms
        .iter()
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| t.len() >= 3 && !t.starts_with("[redacted_"))
        .collect();
    cleaned.sort_by_key(|t| std::cmp::Reverse(t.len()));
    cleaned.dedup();
    for term in cleaned {
        let tb = term.as_bytes();
        if tb.len() > lower_bytes.len() {
            continue;
        }
        let mut from = 0usize;
        while let Some(pos) = find_ci(lower_bytes, tb, from) {
            let end = pos + tb.len();
            let boundary_ok = boundary_before(bytes, pos) && boundary_after(bytes, end);
            if boundary_ok {
                spans.push(Span {
                    start: pos,
                    end,
                    category: RedactionCategory::RepositoryIdentifier,
                });
            }
            from = end.max(pos + 1);
        }
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn redacts_secrets_paths_emails_urls_and_keeps_stable_placeholders() {
        let mut redactor = Redactor::new(RedactionPolicy {
            sensitive_terms: vec!["AcmeSecretProject".to_string()],
            ..Default::default()
        });
        let input = "key sk-1234567890abcdefghij email dev@example.com path C:\\Users\\Alice\\repo\\file.py url https://localhost:8443/private?token=abc env API_KEY=supersecret123 project AcmeSecretProject key again sk-1234567890abcdefghij";
        let out = redactor.redact(input);
        assert!(!out.contains("sk-1234567890abcdefghij"));
        assert!(!out.contains("dev@example.com"));
        assert!(!out.contains("Alice"));
        assert!(!out.contains("localhost"));
        assert!(!out.contains("supersecret123"));
        assert!(!out.contains("AcmeSecretProject"));
        // Same secret gets the same placeholder within the task.
        let count = out.matches("[REDACTED_API_KEY_1]").count();
        assert_eq!(count, 2);
        let report = redactor.report();
        assert!(report.total_replacements >= 7);
        assert!(report.high_risk_replacements > 0);
        assert!(report.blocked_for_automatic);
        assert_eq!(report.risk_level, "high");
    }

    #[test]
    fn allow_high_risk_opt_in_only_controls_blocking() {
        let mut redactor = Redactor::new(RedactionPolicy {
            allow_high_risk_submission: true,
            ..Default::default()
        });
        let out = redactor.redact("token=abcdef123456");
        assert!(!out.contains("abcdef123456"));
        let report = redactor.report();
        assert!(report.high_risk_replacements > 0);
        assert!(!report.blocked_for_automatic);
    }

    #[test]
    fn redacts_json_values_without_touching_keys() {
        let mut value = json!({
            "objective": "Use key sk-abcdefghijklmnop at C:\\Users\\Bob\\proj",
            "event_id": 12,
            "nested": ["mail bob@example.org", "https://10.0.0.5/admin"]
        });
        let report = redact_json_with_policy(RedactionPolicy::default(), &mut value);
        let serialized = serde_json::to_string(&value).unwrap();
        assert!(!serialized.contains("sk-abcdefghijklmnop"));
        assert!(!serialized.contains("Bob"));
        assert!(!serialized.contains("bob@example.org"));
        assert!(!serialized.contains("10.0.0.5"));
        assert!(serialized.contains("\"objective\""));
        assert!(serialized.contains("\"event_id\":12"));
        assert!(report.blocked_for_automatic);
    }

    #[test]
    fn benign_text_is_not_rewritten() {
        let mut redactor = Redactor::new(RedactionPolicy::default());
        let input = "Fix the failing test in src/main.rs and run cargo test.";
        assert_eq!(redactor.redact(input), input);
        let report = redactor.report();
        assert_eq!(report.total_replacements, 0);
        assert_eq!(report.risk_level, "low");
        assert!(!report.blocked_for_automatic);
    }
}
