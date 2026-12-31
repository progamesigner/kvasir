use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use rusqlite::{Transaction, TransactionBehavior};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::manifest::RepoManifests;
use crate::parser::{ParsedFile, detect_language, parse_source};
use crate::store::{FileStamp, Store};

const SKIP_DIRS: &[&str] = &[
    ".git",
    ".worktrees",
    ".venv",
    "venv",
    "node_modules",
    "target",
    "dist",
    "__pycache__",
    ".pytest_cache",
    ".ruff_cache",
    ".mypy_cache",
    ".next",
    ".nuxt",
    "vendor",
    ".cache",
];
const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// Files parsed before each round of inserts, which bounds the source text held in memory.
const BATCH_FILES: usize = 256;

struct Task {
    path: PathBuf,
    rel_path: String,
    language: &'static str,
    size_bytes: i64,
    ctime_ns: i64,
    previous_sha256: Option<String>,
}

enum Outcome {
    Parsed(FileStamp, String, ParsedFile),
    SameContent(FileStamp),
    Binary,
    Failed,
}

/// Open the index, rebuilding it from its recorded repos when the schema version differs.
pub fn open_index(path: &Path) -> Result<Store> {
    let store = Store::connect(path)?;
    if store.is_current()? {
        return Ok(store);
    }
    let tx = Transaction::new_unchecked(&store.conn, TransactionBehavior::Immediate)?;
    // Another process may have rebuilt it while this one waited for the lock.
    if !store.is_current()? {
        for root in store.reset()? {
            eprintln!("kvasir: index schema changed, rebuilding {root}");
            match index_repo(&store, &root) {
                Ok(result) if result["error_files"] != 0 => {
                    let count = &result["error_files"];
                    eprintln!("kvasir: could not read {count} files or directories in {root}");
                }
                Ok(_) => {}
                Err(error) => eprintln!("kvasir: dropped {root} from the index: {error:#}"),
            }
        }
        store.resolve_cross_repo_deps()?;
    }
    tx.commit()?;
    Ok(store)
}

pub fn index_many(store: &Store, paths: &[String]) -> Result<Value> {
    let start = Instant::now();
    let mut repos = Vec::new();
    let tx = Transaction::new_unchecked(&store.conn, TransactionBehavior::Immediate)?;
    store.delete_missing_repos()?;
    for path in paths {
        repos.push(index_repo(store, path)?);
    }
    let linked = store.resolve_cross_repo_deps()?;
    tx.commit()?;
    Ok(json!({
        "repos": repos,
        "cross_repo_edges_linked": linked,
        "total_elapsed_ms": elapsed_ms(start),
    }))
}

fn index_repo(store: &Store, path: &str) -> Result<Value> {
    let start = Instant::now();
    let root = fs::canonicalize(path)
        .with_context(|| format!("Repository path does not exist: {path}"))?;
    if !root.is_dir() {
        bail!("Repository path is not a directory: {path}");
    }
    let name = root.file_name().unwrap_or_default().to_string_lossy();
    let root_path = root.to_string_lossy();

    let mut files = Vec::new();
    let mut unreadable = Vec::new();
    walk(&root, &mut files, &mut unreadable).with_context(|| format!("read {root_path}"))?;

    let existing = store.repo_files(&name)?;
    let mut manifests = RepoManifests::default();
    let mut seen = HashSet::new();
    let mut tasks = Vec::new();
    let (mut indexed, mut skipped, mut deleted, mut errors) = (0, 0, 0, unreadable.len());
    for path in files {
        let rel_path = path.strip_prefix(&root)?.to_string_lossy().into_owned();
        manifests.add(&path, &rel_path);
        let Some(language) = detect_language(&path) else {
            continue;
        };
        let Ok(meta) = fs::metadata(&path) else {
            seen.insert(rel_path);
            errors += 1;
            continue;
        };
        if meta.len() > MAX_FILE_BYTES {
            continue;
        }
        seen.insert(rel_path.clone());
        let size_bytes = meta.len() as i64;
        let ctime_ns = meta.ctime() * 1_000_000_000 + meta.ctime_nsec();
        let previous = existing.get(&rel_path);
        if previous.is_some_and(|p| p.ctime_ns == ctime_ns && p.size_bytes == size_bytes) {
            skipped += 1;
            continue;
        }
        tasks.push(Task {
            path,
            rel_path,
            language,
            size_bytes,
            ctime_ns,
            previous_sha256: previous.map(|p| p.sha256.clone()),
        });
    }

    // With the default 2 MB, a large index writes the same pages many times.
    store.conn.pragma_update(None, "cache_size", -65536)?;
    store.upsert_repo(&name, &root_path, &manifests)?;
    for batch in tasks.chunks(BATCH_FILES) {
        let outcomes: Vec<Outcome> = batch.par_iter().map(process).collect();
        for (task, outcome) in batch.iter().zip(outcomes) {
            match outcome {
                Outcome::Parsed(stamp, content, parsed) => {
                    if task.previous_sha256.is_some() {
                        store.delete_file(&name, &task.rel_path)?;
                    }
                    store.insert_file(
                        &name,
                        &task.rel_path,
                        task.language,
                        &stamp,
                        &content,
                        &parsed,
                    )?;
                    indexed += 1;
                }
                Outcome::SameContent(stamp) => {
                    store.touch_file(&name, &task.rel_path, &stamp)?;
                    skipped += 1;
                }
                Outcome::Binary => {
                    seen.remove(&task.rel_path);
                }
                Outcome::Failed => errors += 1,
            }
        }
    }
    for dir in &unreadable {
        let kept = |path: &&String| root.join(path).starts_with(dir);
        seen.extend(existing.keys().filter(kept).cloned());
    }
    for rel_path in existing.keys().filter(|path| !seen.contains(*path)) {
        store.delete_file(&name, rel_path)?;
        deleted += 1;
    }

    Ok(json!({
        "repo": name,
        "root_path": root_path,
        "indexed_files": indexed,
        "skipped_files": skipped,
        "deleted_files": deleted,
        "error_files": errors,
        "packages": manifests.package_names,
        "elapsed_ms": elapsed_ms(start),
    }))
}

/// Collect the files under `dir` in directory order, without following symlinks.
fn walk(dir: &Path, files: &mut Vec<PathBuf>, unreadable: &mut Vec<PathBuf>) -> Result<()> {
    let mut dirs = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            if !SKIP_DIRS.iter().any(|skip| entry.file_name() == *skip) {
                dirs.push(path);
            }
        } else if kind.is_file() {
            files.push(path);
        }
    }
    for dir in dirs {
        if walk(&dir, files, unreadable).is_err() {
            unreadable.push(dir);
        }
    }
    Ok(())
}

fn process(task: &Task) -> Outcome {
    let Ok(raw) = fs::read(&task.path) else {
        return Outcome::Failed;
    };
    if raw.iter().take(4096).any(|byte| *byte == 0) {
        return Outcome::Binary;
    }
    let stamp = FileStamp {
        ctime_ns: task.ctime_ns,
        size_bytes: task.size_bytes,
        sha256: hex(&Sha256::digest(&raw)),
    };
    if task.previous_sha256.as_ref() == Some(&stamp.sha256) {
        return Outcome::SameContent(stamp);
    }
    // FTS5 stops reading at a NUL.
    let content = String::from_utf8_lossy(&raw).replace('\0', " ");
    match parse_source(task.language, &content) {
        Ok(parsed) => Outcome::Parsed(stamp, content, parsed),
        Err(_) => Outcome::Failed,
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn elapsed_ms(start: Instant) -> f64 {
    (start.elapsed().as_secs_f64() * 100_000.0).round() / 100.0
}
