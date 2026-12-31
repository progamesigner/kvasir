use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::Result;
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use fancy_regex::{Regex, RegexBuilder};
use regex_syntax::hir::{Hir, HirKind};
use serde_json::{Value, json};

use crate::store::Store;

pub struct SearchQuery<'a> {
    pub query: &'a str,
    pub repo: Option<&'a str>,
    pub language: Option<&'a str>,
    pub regex: bool,
    pub case_sensitive: bool,
    pub limit: i64,
}

/// Search with Zoekt when it is configured and reachable, otherwise with SQLite FTS5.
pub fn search(store: &Store, zoekt_url: Option<&str>, query: &SearchQuery) -> Result<Vec<Value>> {
    if let Some(url) = zoekt_url {
        match search_zoekt(url, query) {
            Ok(hits) => return Ok(hits),
            Err(error) => eprintln!("kvasir: Zoekt search failed, using SQLite: {error:#}"),
        }
    }
    search_sqlite(store, query)
}

fn search_zoekt(url: &str, query: &SearchQuery) -> Result<Vec<Value>> {
    let mut parts = vec![if query.regex {
        query.query.to_string()
    } else {
        escape(query.query)
    }];
    if let Some(repo) = query.repo {
        parts.push(format!("repo:^{}$", escape(repo)));
    }
    if let Some(language) = query.language {
        parts.push(format!("lang:{language}"));
    }
    if query.case_sensitive {
        parts.push("case:yes".into());
    }
    let data: Value = ureq::post(format!("{}/api/search", url.trim_end_matches('/')))
        .config()
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .send_json(json!({"Q": parts.join(" "), "Opts": {"MaxDocDisplayCount": query.limit}}))?
        .body_mut()
        .read_json()?;

    let mut hits = Vec::new();
    for file in data["Result"]["Files"].as_array().into_iter().flatten() {
        let text = |field: &str| file[field].as_str().unwrap_or_default();
        for line in file["LineMatches"].as_array().into_iter().flatten() {
            let raw = line["Line"].as_str().unwrap_or_default();
            let decoded = BASE64_STANDARD.decode(raw);
            let source = decoded.map_or(raw.into(), |b| String::from_utf8_lossy(&b).into_owned());
            hits.push(hit(
                text("Repository"),
                text("FileName"),
                &text("Language").to_lowercase(),
                line["LineNumber"].as_u64().unwrap_or_default(),
                &source,
                "zoekt",
            ));
            if hits.len() as i64 >= query.limit {
                return Ok(hits);
            }
        }
    }
    Ok(hits)
}

fn search_sqlite(store: &Store, query: &SearchQuery) -> Result<Vec<Value>> {
    let source = if query.regex {
        query.query.into()
    } else {
        fancy_regex::escape(query.query)
    };
    let pattern: Regex = RegexBuilder::new(&source)
        .case_insensitive(!query.case_sensitive)
        .build()?;

    let trigrams = fts_filter(&source);
    let filter = if trigrams.is_empty() {
        "?3 = ''"
    } else {
        "file_fts MATCH ?3"
    };
    let mut stmt = store.conn.prepare_cached(&format!(
        "SELECT repo, rel_path, language, content FROM file_fts
         WHERE (?1 IS NULL OR repo = ?1) AND (?2 IS NULL OR language = ?2) AND {filter}"
    ))?;
    let mut rows = stmt.query((query.repo, query.language, trigrams))?;

    let mut hits = Vec::new();
    while let Some(row) = rows.next()? {
        for (i, line) in row.get_ref(3)?.as_str()?.lines().enumerate() {
            if pattern.is_match(line)? {
                hits.push(hit(
                    row.get_ref(0)?.as_str()?,
                    row.get_ref(1)?.as_str()?,
                    row.get_ref(2)?.as_str()?,
                    i as u64 + 1,
                    line,
                    "sqlite",
                ));
                if hits.len() as i64 >= query.limit {
                    return Ok(hits);
                }
            }
        }
    }
    Ok(hits)
}

fn hit(
    repo: &str,
    rel_path: &str,
    language: &str,
    line: u64,
    source: &str,
    backend: &str,
) -> Value {
    json!({
        "repo": repo,
        "rel_path": rel_path,
        "language": language,
        "line": line,
        "snippet": source.trim().chars().take(200).collect::<String>(),
        "backend": backend,
    })
}

/// Escape a literal for Zoekt, including the spaces that would otherwise split the query.
fn escape(literal: &str) -> String {
    literal
        .chars()
        .flat_map(|c| {
            let special = r"()[]{}?*+-|^$\.&~#".contains(c) || c.is_ascii_whitespace();
            special.then_some('\\').into_iter().chain([c])
        })
        .collect()
}

/// An FTS5 expression that narrows the candidate files, or "" when every file is a candidate.
fn fts_filter(pattern: &str) -> String {
    // The two regex parsers disagree on which spaces the x flag ignores.
    let mut groups = pattern.split("(?").skip(1);
    if groups.any(|flags| {
        flags
            .trim_start_matches(['i', 'm', 's', 'u', 'U', 'R', '-'])
            .starts_with('x')
    }) {
        return String::new();
    }
    let mut text = String::new();
    // Look-around and backreferences are errors here, which leaves the pattern unfiltered.
    if let Ok(hir) = regex_syntax::parse(pattern) {
        push_required(&hir, &mut text);
    }
    // FTS5 and the regex engine disagree on the case of some non-ASCII letters.
    let cased = |c: char| !c.is_ascii() && (c.is_lowercase() || c.is_uppercase());
    let chars: Vec<char> = text.chars().collect();
    let trigrams: BTreeSet<String> = chars
        .windows(3)
        .filter(|trigram| !trigram.iter().any(|c| *c == UNKNOWN || cased(*c)))
        .map(|trigram| format!("\"{}\"", String::from_iter(trigram).replace('"', "\"\"")))
        .collect();
    Vec::from_iter(trigrams).join(" AND ")
}

/// Stands for text that differs between matches; the index holds no NUL.
const UNKNOWN: char = '\0';

/// Append the text every match contains.
fn push_required(hir: &Hir, text: &mut String) {
    match hir.kind() {
        HirKind::Empty | HirKind::Look(_) => {}
        HirKind::Literal(literal) => text.push_str(&String::from_utf8_lossy(&literal.0)),
        HirKind::Capture(group) => push_required(&group.sub, text),
        HirKind::Concat(parts) => parts.iter().for_each(|part| push_required(part, text)),
        _ => text.push(UNKNOWN),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::ParsedFile;
    use crate::store::FileStamp;

    fn matching_lines(store: &Store, query: &str, case_sensitive: bool) -> Vec<String> {
        let query = SearchQuery {
            query,
            repo: None,
            language: None,
            regex: true,
            case_sensitive,
            limit: i64::MAX,
        };
        let hits = search_sqlite(store, &query).unwrap();
        hits.iter()
            .map(|hit| hit["rel_path"].as_str().unwrap().into())
            .collect()
    }

    fn index(files: impl Iterator<Item = (String, String)>) -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::connect(&dir.path().join("index.db")).unwrap();
        store.reset().unwrap();
        let stamp = FileStamp {
            ctime_ns: 0,
            size_bytes: 0,
            sha256: String::new(),
        };
        for (path, text) in files {
            let parsed = ParsedFile::default();
            store
                .insert_file("r", &path, "go", &stamp, &text, &parsed)
                .unwrap();
        }
        (dir, store)
    }

    #[test]
    fn unfiltered_regex_reaches_every_file() {
        let files = (0..=500).map(|i| (i.to_string(), format!("call{i}()")));
        let (_dir, store) = index(files);
        assert_eq!(matching_lines(&store, r"call500\(", true), ["500"]);
    }

    /// Every pattern of up to three atoms must find what a scan without the FTS filter finds.
    #[test]
    fn regex_filter_never_hides_a_match() {
        let atoms = [
            "foo",
            "Bar",
            "k",
            " ",
            "_",
            "é",
            "²",
            r"\b",
            r"\B",
            r"\w+",
            r"\d",
            ".",
            r"\x41",
            r"\p{Lu}",
            "{0,}",
            "{0}",
            "?",
            "(foo)",
            "(?x)foo\u{a0}Bar",
            "აბგ",
            "(?i)",
            "(?-u:\\b)",
            "^",
            "$",
            r"(?=foo)",
            r"\<",
            r"\n",
        ];
        let sides = [
            "", " ", "-", "_", "x", "A", "7", "é", "²", "\u{301}", "\u{e000}", "k",
        ];
        let mut lines: Vec<String> = ["ſ", "\u{212a}", "Foo Bar", "foo-BAR", "foo\u{a0}Bar", "ᲐᲑᲒ"]
            .map(Into::into)
            .into();
        for word in ["foo", "Bar", "k"] {
            for left in sides {
                lines.extend(sides.map(|right| format!("{left}{word}{right}")));
            }
        }

        let lines: BTreeSet<String> = lines.into_iter().collect();
        let (_dir, store) = index(lines.iter().map(|line| (line.clone(), line.clone())));

        let mut patterns: Vec<String> = vec![String::new()];
        let mut filtered = 0;
        for _ in 0..3 {
            patterns = patterns
                .iter()
                .flat_map(|p| atoms.map(|a| format!("{p}{a}")))
                .collect();
            for pattern in &patterns {
                if fts_filter(pattern).is_empty() {
                    continue;
                }
                for case_sensitive in [false, true] {
                    let regex = RegexBuilder::new(pattern)
                        .case_insensitive(!case_sensitive)
                        .build();
                    let Ok(regex) = regex else { continue };
                    let mut found = matching_lines(&store, pattern, case_sensitive);
                    found.sort();
                    let scan = lines.iter().filter(|line| regex.is_match(line).unwrap());
                    assert_eq!(found, scan.cloned().collect::<Vec<_>>(), "{pattern}");
                    filtered += 1;
                }
            }
        }
        assert!(filtered > 100, "the filter was used only {filtered} times");
        for (pattern, trigrams) in [
            (r"\bfoo\b", r#""foo""#),
            (r"^use (\w+)::x", r#""::x" AND "se " AND "use""#),
            (r"Raft\w+", r#""Raf" AND "aft""#),
            ("naïve", ""),
        ] {
            assert_eq!(fts_filter(pattern), trigrams, "{pattern}");
        }
    }
}
