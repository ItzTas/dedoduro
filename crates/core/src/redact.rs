use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const GITLEAKS_TAG: &str = "v8.30.1";

const RULES: [(&str, &str); 10] = [
    ("github-pat", r"ghp_[0-9a-zA-Z]{36,}"),
    ("github-fine-grained-pat", r"github_pat_[0-9a-zA-Z_]{82,}"),
    (
        "gitlab-pat-routable",
        r"(?-u:\b)glpat-[0-9a-zA-Z_-]{27,300}\.[0-9a-z]{2}[0-9a-z]{7}(?-u:\b)",
    ),
    ("gitlab-pat", r"glpat-[0-9a-zA-Z_-]{20}"),
    ("aws-access-key-id", r"(?-u:\b)(AKIA[A-Z2-7]{16})(?-u:\b)"),
    (
        "private-key",
        r"(?i)-----BEGIN[ A-Z0-9_-]{0,100}PRIVATE KEY(?: BLOCK)?-----[\s\S-]{64,}?KEY(?: BLOCK)?-----",
    ),
    (
        "age-secret-key",
        r"AGE-SECRET-KEY-1[QPZRY9X8GF2TVDW0S3JN54KHCE6MUA7L]{58}",
    ),
    (
        "anthropic-api-key",
        r#"(?-u:\b)(sk-ant-api03-[a-zA-Z0-9_\-]{93}AA)(?:[\x60'"\s;]|\\[nr]|$)"#,
    ),
    (
        "slack-bot-token",
        r"xoxb-[0-9]{10,13}-[0-9]{10,13}[a-zA-Z0-9-]*",
    ),
    (
        "jwt",
        r#"(?-u:\b)(ey[a-zA-Z0-9]{17,}\.ey[a-zA-Z0-9/\\_-]{17,}\.(?:[a-zA-Z0-9/\\_-]{10,}={0,2})?)(?:[\x60'"\s;]|\\[nr]|$)"#,
    ),
];

static COMPILED: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    RULES
        .iter()
        .map(|(name, pattern)| {
            let regex = Regex::new(pattern).expect("redaction rule must compile");
            (*name, regex)
        })
        .collect()
});

pub struct Redacted {
    pub text: String,
    pub hits: Vec<&'static str>,
}

pub struct Redactor {
    exceptions: HashSet<[u8; 32]>,
}

pub fn exception_hash(value: &str) -> [u8; 32] {
    Sha256::digest(value.as_bytes()).into()
}

impl Redactor {
    pub fn new(exceptions: Vec<[u8; 32]>) -> Self {
        Self {
            exceptions: exceptions.into_iter().collect(),
        }
    }

    pub fn redact(&self, text: &str) -> Redacted {
        let mut current = text.to_string();
        let mut hits = Vec::new();
        for (name, regex) in COMPILED.iter() {
            if let Some(next) = self.apply(name, regex, &current) {
                current = next;
                hits.push(*name);
            }
        }
        Redacted {
            text: current,
            hits,
        }
    }

    pub fn redact_value(&self, value: &mut Value) -> Vec<&'static str> {
        let mut hits = Vec::new();
        self.walk(value, &mut hits);
        hits
    }

    fn walk(&self, value: &mut Value, hits: &mut Vec<&'static str>) {
        match value {
            Value::String(text) => {
                let redacted = self.redact(text);
                *text = redacted.text;
                for hit in redacted.hits {
                    if !hits.contains(&hit) {
                        hits.push(hit);
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|item| self.walk(item, hits)),
            Value::Object(map) => map.values_mut().for_each(|item| self.walk(item, hits)),
            _ => {}
        }
    }

    fn apply(&self, name: &str, regex: &Regex, text: &str) -> Option<String> {
        let mut out = String::with_capacity(text.len());
        let mut last = 0;
        let mut replaced = false;
        for captures in regex.captures_iter(text) {
            let secret = captures.get(1).or_else(|| captures.get(0))?;
            if self.exceptions.contains(&exception_hash(secret.as_str())) {
                continue;
            }
            out.push_str(&text[last..secret.start()]);
            out.push_str("[REDACTED:");
            out.push_str(name);
            out.push(']');
            last = secret.end();
            replaced = true;
        }
        if !replaced {
            return None;
        }
        out.push_str(&text[last..]);
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const RULE_NAMES: [&str; 10] = [
        "github-pat",
        "github-fine-grained-pat",
        "gitlab-pat-routable",
        "gitlab-pat",
        "aws-access-key-id",
        "private-key",
        "age-secret-key",
        "anthropic-api-key",
        "slack-bot-token",
        "jwt",
    ];
    const SECRETS: &str = include_str!("../testdata/redaction/secrets.txt");
    const ORDINARY: &str = include_str!("../testdata/redaction/ordinary.txt");
    const SCANNER_BREAK: char = '·';

    struct Sample {
        rule: &'static str,
        input: String,
        expected: &'static str,
    }

    fn samples() -> Vec<Sample> {
        SECRETS
            .split("### ")
            .filter(|block| !block.trim().is_empty())
            .map(|block| {
                let (rule, rest) = block.split_once('\n').unwrap();
                let (input, expected) = rest.split_once("\n--- expected\n").unwrap();
                Sample {
                    rule,
                    input: input.replace(SCANNER_BREAK, ""),
                    expected: expected.trim_end_matches('\n'),
                }
            })
            .collect()
    }

    #[test]
    fn every_rule_compiles() {
        for (name, pattern) in RULES {
            assert!(Regex::new(pattern).is_ok(), "rule {name}");
        }
        let rule_names: Vec<&str> = RULES.iter().map(|(name, _)| *name).collect();
        assert_eq!(rule_names, RULE_NAMES);
        let sample_rules: Vec<&str> = samples().iter().map(|sample| sample.rule).collect();
        assert_eq!(sample_rules, RULE_NAMES);
    }

    #[test]
    fn longer_tokens_leave_no_tail() {
        let redactor = Redactor::new(Vec::new());
        let github = format!("ghp_{}", "aB3".repeat(20));
        let fine_grained = format!("github_pat_{}", "x_Y9".repeat(25));
        let gitlab = format!("glpat-{}.ab1cd23ef", "q7-Z".repeat(10));
        for (token, rule) in [
            (github, "github-pat"),
            (fine_grained, "github-fine-grained-pat"),
            (gitlab, "gitlab-pat-routable"),
        ] {
            let redacted = redactor.redact(&format!("see {token} here"));
            assert_eq!(redacted.text, format!("see [REDACTED:{rule}] here"));
            assert_eq!(redacted.hits, vec![rule]);
        }
    }

    #[test]
    fn each_rule_redacts_its_sample() {
        let redactor = Redactor::new(Vec::new());
        for sample in samples() {
            let redacted = redactor.redact(&sample.input);
            assert_eq!(redacted.text, sample.expected, "rule {}", sample.rule);
            assert_eq!(redacted.hits, vec![sample.rule]);
        }
    }

    #[test]
    fn ordinary_text_is_untouched() {
        let redacted = Redactor::new(Vec::new()).redact(ORDINARY);
        assert_eq!(redacted.text, ORDINARY);
        assert!(redacted.hits.is_empty());
    }

    #[test]
    fn exception_skips_exact_value_only() {
        let first = concat!("ghp_", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        let second = concat!("ghp_", "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
        let redactor = Redactor::new(vec![exception_hash(first)]);
        let redacted = redactor.redact(&format!("{first} and {second}"));
        assert_eq!(redacted.text, format!("{first} and [REDACTED:github-pat]"));
        assert_eq!(redacted.hits, vec!["github-pat"]);
        let only_excepted = redactor.redact(first);
        assert_eq!(only_excepted.text, first);
        assert!(only_excepted.hits.is_empty());
    }

    #[test]
    fn redact_value_walks_nested_strings() {
        let token = concat!("ghp_", "cccccccccccccccccccccccccccccccccccc");
        let key = concat!("AKIA", "ABCDEFGHIJKLMNOP");
        let mut value = json!({
            "title": format!("leak {token}"),
            "count": 3,
            "nested": {"list": ["fine", format!("id {key}"), {"deep": token}]},
            "flag": true,
            "nothing": null
        });
        let mut hits = Redactor::new(Vec::new()).redact_value(&mut value);
        hits.sort_unstable();
        assert_eq!(hits, vec!["aws-access-key-id", "github-pat"]);
        assert_eq!(
            value,
            json!({
                "title": "leak [REDACTED:github-pat]",
                "count": 3,
                "nested": {"list": ["fine", "id [REDACTED:aws-access-key-id]", {"deep": "[REDACTED:github-pat]"}]},
                "flag": true,
                "nothing": null
            })
        );
    }
}
