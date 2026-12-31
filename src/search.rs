use std::collections::HashSet;
use std::time::Duration;

use anyhow::Result;
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use fancy_regex::{Regex, RegexBuilder};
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

    let tokens = fts_tokens(query.query, query.regex);
    let filter = if tokens.is_empty() {
        "?3 = ''"
    } else {
        "file_fts MATCH ?3"
    };
    let mut stmt = store.conn.prepare_cached(&format!(
        "SELECT repo, rel_path, language, content FROM file_fts
         WHERE (?1 IS NULL OR repo = ?1) AND (?2 IS NULL OR language = ?2) AND {filter}
         LIMIT 500"
    ))?;
    let mut rows = stmt.query((query.repo, query.language, tokens))?;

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

/// An FTS5 expression that narrows the candidate files, or "" when the query has no usable words.
fn fts_tokens(query: &str, regex: bool) -> String {
    if regex && query.contains(['|', '[', '?', '*']) {
        return String::new();
    }
    let mut seen = HashSet::new();
    let tokens: Vec<String> = query
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|word| word.len() >= 3 && seen.insert(*word))
        .take(5)
        .map(|word| format!("\"{word}\""))
        .collect();
    tokens.join(" AND ")
}
