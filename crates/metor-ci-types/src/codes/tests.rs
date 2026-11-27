use std::collections::BTreeMap;
use std::path::PathBuf;

use super::*;

fn update() -> bool {
    std::env::var_os("UPDATE_CODES").is_some()
}

fn crate_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel)
}

fn snake(camel: &str) -> String {
    let mut out = String::new();
    for (i, c) in camel.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

#[test]
fn names_snake_case_match_variants() {
    for code in REGISTRY.iter().copied() {
        assert_eq!(snake(&format!("{code:?}")), code.name(), "{code}");
    }
}

#[test]
fn registry_sorted_and_in_range() {
    let nums: Vec<u16> = REGISTRY.iter().map(|c| c.number()).collect();
    assert!(
        nums.windows(2).all(|w| w[0] < w[1]),
        "registry must be sorted"
    );
    assert!(nums.iter().all(|n| (1000..=5999).contains(n)));
}

#[test]
fn parse_roundtrip() {
    for code in REGISTRY.iter().copied() {
        assert_eq!(Code::parse(code.as_str()), Some(code));
        assert_eq!(Code::by_name(code.name()), Some(code));
        assert_eq!(Code::by_number(code.number()), Some(code));
    }
    assert_eq!(Code::parse("MCI-0000"), Some(Code::Unknown));
    assert_eq!(Code::parse("MCI-9999"), None);
    assert_eq!(Code::parse("1004"), None);
}

#[test]
fn unknown_code_deserializes_to_unknown() {
    let c: Code = serde_json::from_str("\"MCI-4999\"").unwrap();
    assert_eq!(c, Code::Unknown);
    assert_eq!(Code::Unknown.help(), Code::ClientUnknownCode.help());
    let c: Code = serde_json::from_str("\"MCI-1004\"").unwrap();
    assert_eq!(c, Code::TaskCycle);
    assert_eq!(
        serde_json::to_string(&Code::TaskCycle).unwrap(),
        "\"MCI-1004\""
    );
}

#[test]
fn http_status_defaults_to_500() {
    assert_eq!(Code::TaskCycle.http_status(), 422);
    assert_eq!(Code::Usage.http_status_opt(), None);
    assert_eq!(Code::Usage.http_status(), 500);
}

/// `codes.lock` is an append-only ledger of every code ever issued, so numbers are never reused.
#[test]
fn ledger() {
    let path = crate_path("codes.lock");
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let mut lock: BTreeMap<u16, (String, bool)> = BTreeMap::new();
    let mut prev = 0;
    for line in text
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
    {
        let mut parts = line.split_whitespace();
        let num: u16 = parts
            .next()
            .and_then(|n| n.parse().ok())
            .expect("lock line starts with a number");
        let name = parts.next().expect("lock line has a name").to_string();
        let retired = parts.next() == Some("retired");
        assert!(
            num > prev,
            "codes.lock must be sorted with no duplicates (at {num})"
        );
        prev = num;
        lock.insert(num, (name, retired));
    }

    let mut missing = Vec::new();
    for code in REGISTRY.iter().copied() {
        match lock.get(&code.number()) {
            Some((_, true)) => panic!("{code} reuses a retired number"),
            Some((name, false)) => {
                assert_eq!(name, code.name(), "{code} was renamed; renames are reuse")
            }
            None => missing.push(code),
        }
    }
    for (num, (name, retired)) in &lock {
        if !retired {
            assert!(
                Code::by_number(*num).is_some(),
                "{num} {name} vanished from the registry; mark it retired"
            );
        }
    }

    if missing.is_empty() {
        return;
    }
    assert!(
        update(),
        "codes missing from codes.lock (run `just gen-errors`): {:?}",
        missing.iter().map(|c| c.as_str()).collect::<Vec<_>>()
    );
    for code in missing {
        lock.insert(code.number(), (code.name().to_string(), false));
    }
    let mut out = String::from(
        "# Append-only ledger of every metor-ci error code ever issued. Never edit or reuse lines.\n",
    );
    for (num, (name, retired)) in lock {
        out += &format!("{num} {name}{}\n", if retired { " retired" } else { "" });
    }
    std::fs::write(path, out).unwrap();
}

fn render_docs() -> String {
    const RANGES: &[(u16, u16, &str)] = &[
        (1000, 1099, "Create validation"),
        (1100, 1999, "Update and transition validation"),
        (2000, 2999, "Auth"),
        (3000, 3089, "API and server"),
        (3090, 3099, "Internal and database"),
        (4000, 4999, "Runner"),
        (5000, 5099, "Client"),
        (5100, 5199, "CLI"),
        (5200, 5999, "Config"),
    ];
    let mut out = String::from(
        "# metor-ci error codes\n\n<!-- Generated from metor_ci_types::codes::REGISTRY by `just gen-errors`. Do not edit. -->\n",
    );
    for (lo, hi, title) in RANGES {
        let rows: Vec<_> = REGISTRY
            .iter()
            .filter(|c| (*lo..=*hi).contains(&c.number()))
            .collect();
        if rows.is_empty() {
            continue;
        }
        out += &format!(
            "\n## {title} ({lo}–{hi})\n\n| Code | Name | HTTP | Help |\n|---|---|---|---|\n"
        );
        for c in rows {
            let status = c
                .http_status_opt()
                .map_or("–".to_string(), |s| s.to_string());
            out += &format!(
                "| {} | `{}` | {} | {} |\n",
                c.as_str(),
                c.name(),
                status,
                c.help().replace('|', "\\|")
            );
        }
    }
    out
}

#[test]
fn docs_up_to_date() {
    let path = crate_path("../../docs/errors.md");
    let want = render_docs();
    if update() {
        std::fs::write(&path, &want).unwrap();
        return;
    }
    let have = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        have == want,
        "docs/errors.md is stale; run `just gen-errors`"
    );
}
