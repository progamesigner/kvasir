use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, ensure};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension, ToSql, params};
use serde_json::{Map, Value, json};

use crate::manifest::{ManifestDep, RepoManifests};
use crate::parser::ParsedFile;

/// Raise this whenever schema.sql or the parser output changes; old indexes are then rebuilt.
const SCHEMA_VERSION: i64 = 3;

/// What the index knows about a file, used to skip unchanged ones.
pub struct FileStamp {
    pub ctime_ns: i64,
    pub size_bytes: i64,
    pub sha256: String,
}

pub struct Store {
    pub conn: Connection,
}

impl Store {
    pub fn connect(path: &Path) -> Result<Store> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        // Indexing a large repo holds the write lock for minutes.
        conn.busy_timeout(Duration::from_secs(600))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.set_prepared_statement_cache_capacity(32);
        Ok(Store { conn })
    }

    pub fn is_current(&self) -> Result<bool> {
        let version: i64 = self
            .conn
            .pragma_query_value(None, "user_version", |row| row.get(0))?;
        Ok(version == SCHEMA_VERSION)
    }

    /// Empty the index and return the root paths it held.
    pub fn reset(&self) -> Result<Vec<String>> {
        let mut roots = Vec::new();
        if self.conn.table_exists(None, "repos")? {
            let mut stmt = self.conn.prepare("SELECT root_path FROM repos")?;
            roots = stmt
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
        }
        self.conn.execute_batch(include_str!("schema.sql"))?;
        self.conn
            .pragma_update(None, "user_version", SCHEMA_VERSION)?;
        Ok(roots)
    }

    pub fn upsert_repo(&self, name: &str, root: &str, manifests: &RepoManifests) -> Result<()> {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)?;
        let changed = self.conn.execute(
            "INSERT INTO repos (name, root_path, indexed_at, package_names_json)
             VALUES (?, ?, ?, ?)
             ON CONFLICT(name) DO UPDATE SET
                 indexed_at = excluded.indexed_at,
                 package_names_json = excluded.package_names_json
             WHERE root_path = excluded.root_path",
            params![
                name,
                root,
                now.as_secs_f64(),
                serde_json::to_string(&manifests.package_names)?
            ],
        )?;
        ensure!(
            changed == 1,
            "{root}: another repository named {name} is already indexed"
        );
        self.replace_repo_deps(name, &manifests.dependencies)
    }

    fn replace_repo_deps(&self, repo: &str, deps: &[ManifestDep]) -> Result<()> {
        self.conn
            .execute("DELETE FROM repo_deps WHERE source_repo = ?", [repo])?;
        let mut insert = self.conn.prepare(
            "INSERT OR IGNORE INTO repo_deps
                 (source_repo, target_package, target_repo, dep_type, manifest_path)
             VALUES (?, ?, NULL, ?, ?)",
        )?;
        for dep in deps {
            insert.execute(params![
                repo,
                dep.target_package,
                dep.dep_type,
                dep.manifest_path
            ])?;
        }
        Ok(())
    }

    pub fn delete_missing_repos(&self) -> Result<()> {
        let mut stmt = self.conn.prepare("SELECT name, root_path FROM repos")?;
        let repos: Vec<(String, String)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (name, root) in repos {
            if matches!(std::fs::exists(root), Ok(false)) {
                for sql in [
                    "DELETE FROM file_fts WHERE rowid IN (SELECT id FROM files WHERE repo = ?)",
                    "DELETE FROM files WHERE repo = ?",
                    "DELETE FROM symbols WHERE repo = ?",
                    "DELETE FROM imports WHERE repo = ?",
                    "DELETE FROM symbol_refs WHERE repo = ?",
                    "DELETE FROM repo_deps WHERE source_repo = ?",
                    "DELETE FROM repos WHERE name = ?",
                ] {
                    self.conn.execute(sql, [&name])?;
                }
            }
        }
        Ok(())
    }

    pub fn repo_files(&self, repo: &str) -> Result<HashMap<String, FileStamp>> {
        let mut stmt = self
            .conn
            .prepare("SELECT rel_path, ctime_ns, size_bytes, sha256 FROM files WHERE repo = ?")?;
        let files = stmt.query_map([repo], |row| {
            let stamp = FileStamp {
                ctime_ns: row.get(1)?,
                size_bytes: row.get(2)?,
                sha256: row.get(3)?,
            };
            Ok((row.get(0)?, stamp))
        })?;
        Ok(files.collect::<rusqlite::Result<_>>()?)
    }

    pub fn delete_file(&self, repo: &str, rel_path: &str) -> Result<()> {
        let id: Option<i64> = self
            .conn
            .prepare_cached("SELECT id FROM files WHERE repo = ? AND rel_path = ?")?
            .query_row([repo, rel_path], |row| row.get(0))
            .optional()?;
        for sql in [
            "DELETE FROM file_fts WHERE rowid = ?",
            "DELETE FROM files WHERE id = ?",
        ] {
            self.conn.prepare_cached(sql)?.execute([id])?;
        }
        for sql in [
            "DELETE FROM symbols WHERE repo = ? AND rel_path = ?",
            "DELETE FROM imports WHERE repo = ? AND rel_path = ?",
            "DELETE FROM symbol_refs WHERE repo = ? AND rel_path = ?",
        ] {
            self.conn.prepare_cached(sql)?.execute([repo, rel_path])?;
        }
        Ok(())
    }

    pub fn touch_file(&self, repo: &str, rel_path: &str, stamp: &FileStamp) -> Result<()> {
        self.conn
            .prepare_cached(
                "UPDATE files SET ctime_ns = ?, size_bytes = ? WHERE repo = ? AND rel_path = ?",
            )?
            .execute(params![stamp.ctime_ns, stamp.size_bytes, repo, rel_path])?;
        Ok(())
    }

    /// Add a file that is not in the index; delete its old version first.
    pub fn insert_file(
        &self,
        repo: &str,
        rel_path: &str,
        language: &str,
        stamp: &FileStamp,
        content: &str,
        parsed: &ParsedFile,
    ) -> Result<()> {
        self.conn
            .prepare_cached(
                "INSERT INTO files
                     (repo, rel_path, language, size_bytes, ctime_ns, sha256, line_count)
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )?
            .execute(params![
                repo,
                rel_path,
                language,
                stamp.size_bytes,
                stamp.ctime_ns,
                stamp.sha256,
                parsed.line_count as i64
            ])?;
        self.conn
            .prepare_cached(
                "INSERT INTO file_fts (rowid, repo, rel_path, language, content)
                 VALUES (?, ?, ?, ?, ?)",
            )?
            .execute(params![
                self.conn.last_insert_rowid(),
                repo,
                rel_path,
                language,
                content
            ])?;

        let mut insert = self.conn.prepare_cached(
            "INSERT INTO symbols
                 (repo, rel_path, language, name, qualified_name, kind, parent_name,
                  start_line, end_line, signature)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )?;
        for symbol in &parsed.symbols {
            insert.execute(params![
                repo,
                rel_path,
                language,
                symbol.name,
                symbol.qualified_name,
                symbol.kind,
                symbol.parent_name,
                symbol.start_line as i64,
                symbol.end_line as i64,
                symbol.signature
            ])?;
        }
        let mut insert = self.conn.prepare_cached(
            "INSERT INTO imports (repo, rel_path, language, target, alias, line)
             VALUES (?, ?, ?, ?, ?, ?)",
        )?;
        for import in &parsed.imports {
            insert.execute(params![
                repo,
                rel_path,
                language,
                import.target,
                import.alias,
                import.line as i64
            ])?;
        }
        let mut insert = self.conn.prepare_cached(
            "INSERT INTO symbol_refs (repo, rel_path, symbol_name, line, context)
             VALUES (?, ?, ?, ?, ?)",
        )?;
        for reference in &parsed.references {
            insert.execute(params![
                repo,
                rel_path,
                reference.symbol_name,
                reference.line as i64,
                reference.context
            ])?;
        }
        Ok(())
    }

    /// Link manifest dependencies and imports to the indexed repos that provide those packages.
    pub fn resolve_cross_repo_deps(&self) -> Result<usize> {
        let mut providers: HashMap<String, String> = HashMap::new();
        let mut stmt = self
            .conn
            .prepare("SELECT name, package_names_json FROM repos")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let repo: String = row.get(0)?;
            let packages: Vec<String> = serde_json::from_str(row.get_ref(1)?.as_str()?)?;
            providers.insert(repo.to_lowercase(), repo.clone());
            for package in packages {
                let package = package.to_lowercase();
                providers.insert(package.replace('-', "_"), repo.clone());
                providers.insert(package, repo.clone());
            }
        }

        self.conn.execute_batch(
            "DELETE FROM repo_deps WHERE dep_type = 'import';
             UPDATE repo_deps SET target_repo = NULL;",
        )?;
        let mut linked = 0;

        let mut update = self
            .conn
            .prepare("UPDATE repo_deps SET target_repo = ? WHERE rowid = ?")?;
        let mut stmt = self
            .conn
            .prepare("SELECT rowid, source_repo, target_package FROM repo_deps")?;
        let deps: Vec<(i64, String, String)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (rowid, source, package) in deps {
            let package = package.to_lowercase();
            let target = providers
                .get(&package)
                .or_else(|| providers.get(&package.replace('-', "_")));
            if let Some(target) = target.filter(|target| **target != source) {
                update.execute(params![target, rowid])?;
                linked += 1;
            }
        }

        let mut insert = self.conn.prepare(
            "INSERT OR IGNORE INTO repo_deps
                 (source_repo, target_package, target_repo, dep_type, manifest_path)
             VALUES (?, ?, ?, 'import', '')",
        )?;
        let mut stmt = self
            .conn
            .prepare("SELECT DISTINCT repo, target FROM imports")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let (source, import) = (row.get_ref(0)?.as_str()?, row.get_ref(1)?.as_str()?.trim());
            if import.starts_with('.') {
                continue;
            }
            let provider = package_candidates(import)
                .iter()
                .filter_map(|candidate| providers.get(candidate))
                .find(|provider| *provider != source);
            if let Some(provider) = provider {
                insert.execute([source, import, provider])?;
                linked += 1;
            }
        }
        Ok(linked)
    }

    pub fn list_repos(&self) -> Result<Vec<Value>> {
        let mut repos = self.rows(
            "SELECT r.name, r.root_path, r.indexed_at, r.package_names_json AS packages,
                    COUNT(f.id) AS file_count,
                    COALESCE(SUM(f.line_count), 0) AS total_lines,
                    (SELECT COUNT(*) FROM symbols s WHERE s.repo = r.name) AS symbol_count
             FROM repos r LEFT JOIN files f ON f.repo = r.name
             GROUP BY r.name ORDER BY r.name",
            &[],
        )?;
        for repo in &mut repos {
            repo["packages"] = serde_json::from_str(repo["packages"].as_str().unwrap_or("[]"))?;
            let languages = self.rows(
                "SELECT language, COUNT(*) AS files FROM files
                 WHERE repo = ? GROUP BY language ORDER BY files DESC",
                &[&repo["name"].as_str()],
            )?;
            repo["languages"] = languages
                .iter()
                .map(|row| {
                    (
                        row["language"].as_str().unwrap_or_default(),
                        row["files"].clone(),
                    )
                })
                .collect();
        }
        Ok(repos)
    }

    pub fn find_symbol(
        &self,
        name: &str,
        kind: Option<&str>,
        repo: Option<&str>,
        language: Option<&str>,
        exact: bool,
        limit: i64,
    ) -> Result<Vec<Value>> {
        let matches = if exact {
            "name = ?1"
        } else {
            "instr(lower(name), lower(?1))"
        };
        self.rows(
            &format!(
                "SELECT repo, rel_path, language, name, qualified_name, kind,
                        parent_name, start_line, end_line, signature
                 FROM symbols
                 WHERE {matches}
                   AND (?2 IS NULL OR kind = ?2)
                   AND (?3 IS NULL OR repo = ?3)
                   AND (?4 IS NULL OR language = ?4)
                 ORDER BY name <> ?1, repo, rel_path, start_line
                 LIMIT ?5"
            ),
            &[&name, &kind, &repo, &language, &limit],
        )
    }

    pub fn find_references(
        &self,
        symbol_name: &str,
        repo: Option<&str>,
        limit: i64,
    ) -> Result<Vec<Value>> {
        self.rows(
            "SELECT repo, rel_path, symbol_name, line, context
             FROM symbol_refs
             WHERE symbol_name = ?1 AND (?2 IS NULL OR repo = ?2)
             ORDER BY repo, rel_path, line
             LIMIT ?3",
            &[&symbol_name, &repo, &limit],
        )
    }

    pub fn file_outline(&self, repo: &str, rel_path: &str) -> Result<Vec<Value>> {
        self.rows(
            "SELECT name, qualified_name, kind, parent_name, start_line, end_line, signature
             FROM symbols
             WHERE repo = ? AND rel_path = ?
             ORDER BY start_line, id",
            &[&repo, &rel_path],
        )
    }

    pub fn file_imports(&self, repo: &str, rel_path: &str) -> Result<Vec<Value>> {
        self.rows(
            "SELECT repo, rel_path, language, target, alias, line
             FROM imports
             WHERE repo = ? AND rel_path = ?
             ORDER BY line",
            &[&repo, &rel_path],
        )
    }

    pub fn count_imports(&self, repo: &str) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM imports WHERE repo = ?",
            [repo],
            |row| row.get(0),
        )?)
    }

    pub fn dependency_graph(&self, repo: Option<&str>, include_external: bool) -> Result<Value> {
        let edges = self.rows(
            "SELECT source_repo, target_package, target_repo, dep_type, manifest_path
             FROM repo_deps
             WHERE (?1 OR target_repo IS NOT NULL)
               AND (?2 IS NULL OR source_repo = ?2 OR target_repo = ?2)
             ORDER BY source_repo, target_package",
            &[&include_external, &repo],
        )?;
        let mut dependencies = BTreeSet::new();
        let mut dependents = BTreeSet::new();
        if repo.is_some() {
            for edge in &edges {
                let source = edge["source_repo"].as_str();
                let target = edge["target_repo"].as_str();
                if source == repo {
                    dependencies.extend(target.or(edge["target_package"].as_str()));
                }
                if target == repo {
                    dependents.extend(source);
                }
            }
        }
        Ok(json!({
            "repo": repo,
            "edges": edges,
            "dependencies": dependencies,
            "reverse_dependents": dependents,
        }))
    }

    /// Run a query and return each row as a JSON object keyed by column name.
    fn rows(&self, sql: &str, params: &[&dyn ToSql]) -> Result<Vec<Value>> {
        let mut stmt = self.conn.prepare_cached(sql)?;
        let columns: Vec<String> = stmt.column_names().map(Into::into).collect();
        let rows = stmt.query_map(params, |row| {
            let mut object = Map::new();
            for (i, column) in columns.iter().enumerate() {
                let value = match row.get_ref(i)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(n) => n.into(),
                    ValueRef::Real(x) => x.into(),
                    ValueRef::Text(s) | ValueRef::Blob(s) => String::from_utf8_lossy(s).into(),
                };
                object.insert(column.clone(), value);
            }
            Ok(Value::Object(object))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

/// Package names an import path may refer to, most specific first.
fn package_candidates(import: &str) -> Vec<String> {
    let import = import.to_lowercase();
    let mut candidates = vec![import.clone()];
    if import.contains('/') {
        let parts: Vec<&str> = import.split('/').collect();
        candidates.push(parts[0].into());
        if parts.len() >= 3 {
            candidates.push(parts[..3].join("/"));
        }
    }
    for separator in [".", "::"] {
        if let Some((package, _)) = import.split_once(separator) {
            candidates.push(package.into());
        }
    }
    candidates
}
