from __future__ import annotations

import json
import sqlite3
import time
from pathlib import Path
from typing import Any

from heimdall.models import ManifestDep, ParsedFile

SCHEMA_SQL = """
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS repos (
    name TEXT PRIMARY KEY,
    root_path TEXT NOT NULL,
    indexed_at REAL NOT NULL,
    package_names_json TEXT NOT NULL DEFAULT '[]'
);

CREATE TABLE IF NOT EXISTS files (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo TEXT NOT NULL,
    rel_path TEXT NOT NULL,
    language TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    mtime_ns INTEGER NOT NULL,
    sha256 TEXT NOT NULL,
    line_count INTEGER NOT NULL,
    UNIQUE(repo, rel_path)
);

CREATE VIRTUAL TABLE IF NOT EXISTS file_fts USING fts5(
    repo UNINDEXED,
    rel_path UNINDEXED,
    language UNINDEXED,
    content,
    tokenize = "unicode61 tokenchars '_'"
);

CREATE TABLE IF NOT EXISTS symbols (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo TEXT NOT NULL,
    rel_path TEXT NOT NULL,
    language TEXT NOT NULL,
    name TEXT NOT NULL,
    qualified_name TEXT NOT NULL,
    kind TEXT NOT NULL,
    parent_name TEXT,
    start_line INTEGER NOT NULL,
    end_line INTEGER NOT NULL,
    signature TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS imports (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo TEXT NOT NULL,
    rel_path TEXT NOT NULL,
    language TEXT NOT NULL,
    target TEXT NOT NULL,
    alias TEXT,
    line INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS symbol_refs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo TEXT NOT NULL,
    rel_path TEXT NOT NULL,
    symbol_name TEXT NOT NULL,
    line INTEGER NOT NULL,
    context TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS repo_deps (
    source_repo TEXT NOT NULL,
    target_package TEXT NOT NULL,
    target_repo TEXT,
    dep_type TEXT NOT NULL,
    manifest_path TEXT NOT NULL,
    UNIQUE(source_repo, target_package, dep_type)
);

CREATE INDEX IF NOT EXISTS idx_files_repo ON files(repo);
CREATE INDEX IF NOT EXISTS idx_symbols_name ON symbols(name);
CREATE INDEX IF NOT EXISTS idx_symbols_repo_path ON symbols(repo, rel_path);
CREATE INDEX IF NOT EXISTS idx_symbols_kind ON symbols(kind);
CREATE INDEX IF NOT EXISTS idx_imports_repo_path ON imports(repo, rel_path);
CREATE INDEX IF NOT EXISTS idx_imports_target ON imports(target);
CREATE INDEX IF NOT EXISTS idx_refs_symbol ON symbol_refs(symbol_name);
CREATE INDEX IF NOT EXISTS idx_refs_repo_path ON symbol_refs(repo, rel_path);
CREATE INDEX IF NOT EXISTS idx_repo_deps_source ON repo_deps(source_repo);
CREATE INDEX IF NOT EXISTS idx_repo_deps_target ON repo_deps(target_repo);
"""


class HeimdallStore:
    def __init__(self, db_path: str | Path) -> None:
        self.db_path = Path(db_path)
        self.db_path.parent.mkdir(parents=True, exist_ok=True)
        self.conn = sqlite3.connect(str(self.db_path), check_same_thread=False)
        self.conn.row_factory = sqlite3.Row
        self.conn.executescript(SCHEMA_SQL)

    def close(self) -> None:
        self.conn.close()

    def upsert_repo(self, name: str, root_path: str, package_names: list[str]) -> None:
        self.conn.execute(
            """
            INSERT INTO repos (name, root_path, indexed_at, package_names_json)
            VALUES (?, ?, ?, ?)
            ON CONFLICT(name) DO UPDATE SET
                root_path = excluded.root_path,
                indexed_at = excluded.indexed_at,
                package_names_json = excluded.package_names_json
            """,
            (name, root_path, time.time(), json.dumps(sorted(set(package_names)))),
        )

    def get_repo_files(self, repo: str) -> dict[str, tuple[int, int, str]]:
        rows = self.conn.execute(
            "SELECT rel_path, mtime_ns, size_bytes, sha256 FROM files WHERE repo = ?",
            (repo,),
        ).fetchall()
        return {
            row["rel_path"]: (row["mtime_ns"], row["size_bytes"], row["sha256"])
            for row in rows
        }

    def delete_file(self, repo: str, rel_path: str) -> None:
        row = self.conn.execute(
            "SELECT id FROM files WHERE repo = ? AND rel_path = ?", (repo, rel_path)
        ).fetchone()
        if row is not None:
            self.conn.execute("DELETE FROM file_fts WHERE rowid = ?", (row["id"],))
            self.conn.execute("DELETE FROM files WHERE id = ?", (row["id"],))
        self.conn.execute(
            "DELETE FROM symbols WHERE repo = ? AND rel_path = ?", (repo, rel_path)
        )
        self.conn.execute(
            "DELETE FROM imports WHERE repo = ? AND rel_path = ?", (repo, rel_path)
        )
        self.conn.execute(
            "DELETE FROM symbol_refs WHERE repo = ? AND rel_path = ?", (repo, rel_path)
        )

    def upsert_file(
        self,
        repo: str,
        rel_path: str,
        size_bytes: int,
        mtime_ns: int,
        sha256: str,
        content: str,
        parsed: ParsedFile,
        is_new: bool = False,
    ) -> None:
        if not is_new:
            self.delete_file(repo, rel_path)
        cur = self.conn.execute(
            """
            INSERT INTO files (repo, rel_path, language, size_bytes, mtime_ns, sha256, line_count)
            VALUES (?, ?, ?, ?, ?, ?, ?)
            """,
            (
                repo,
                rel_path,
                parsed.language,
                size_bytes,
                mtime_ns,
                sha256,
                parsed.line_count,
            ),
        )
        file_id = cur.lastrowid
        self.conn.execute(
            "INSERT INTO file_fts (rowid, repo, rel_path, language, content) VALUES (?, ?, ?, ?, ?)",
            (file_id, repo, rel_path, parsed.language, content),
        )
        if parsed.symbols:
            self.conn.executemany(
                """
                INSERT INTO symbols
                    (repo, rel_path, language, name, qualified_name, kind, parent_name,
                     start_line, end_line, signature)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                """,
                [
                    (
                        repo,
                        rel_path,
                        parsed.language,
                        s.name,
                        s.qualified_name,
                        s.kind,
                        s.parent_name,
                        s.start_line,
                        s.end_line,
                        s.signature,
                    )
                    for s in parsed.symbols
                ],
            )
        if parsed.imports:
            self.conn.executemany(
                """
                INSERT INTO imports (repo, rel_path, language, target, alias, line)
                VALUES (?, ?, ?, ?, ?, ?)
                """,
                [
                    (repo, rel_path, parsed.language, imp.target, imp.alias, imp.line)
                    for imp in parsed.imports
                ],
            )
        if parsed.references:
            self.conn.executemany(
                """
                INSERT INTO symbol_refs (repo, rel_path, symbol_name, line, context)
                VALUES (?, ?, ?, ?, ?)
                """,
                [
                    (repo, rel_path, ref.symbol_name, ref.line, ref.context)
                    for ref in parsed.references
                ],
            )

    def replace_repo_deps(self, repo: str, deps: list[ManifestDep]) -> None:
        self.conn.execute("DELETE FROM repo_deps WHERE source_repo = ?", (repo,))
        if deps:
            self.conn.executemany(
                """
                INSERT OR IGNORE INTO repo_deps
                    (source_repo, target_package, target_repo, dep_type, manifest_path)
                VALUES (?, ?, NULL, ?, ?)
                """,
                [(repo, d.target_package, d.dep_type, d.manifest_path) for d in deps],
            )

    def resolve_cross_repo_deps(self) -> int:
        """Link repo_deps and import edges to target repos matching declared package names."""
        rows = self.conn.execute("SELECT name, package_names_json FROM repos").fetchall()
        pkg_to_repo: dict[str, str] = {}
        for row in rows:
            repo_name = row["name"]
            pkg_to_repo[repo_name.lower()] = repo_name
            for pkg in json.loads(row["package_names_json"]):
                pkg_to_repo[pkg.lower()] = repo_name
                pkg_to_repo[pkg.lower().replace("-", "_")] = repo_name

        # Reset and resolve manifest dependencies
        self.conn.execute("UPDATE repo_deps SET target_repo = NULL")
        dep_rows = self.conn.execute(
            "SELECT rowid, source_repo, target_package FROM repo_deps"
        ).fetchall()
        linked = 0
        for row in dep_rows:
            pkg_low = row["target_package"].lower()
            target = pkg_to_repo.get(pkg_low) or pkg_to_repo.get(pkg_low.replace("-", "_"))
            if target and target != row["source_repo"]:
                self.conn.execute(
                    "UPDATE repo_deps SET target_repo = ? WHERE rowid = ?",
                    (target, row["rowid"]),
                )
                linked += 1

        # Also infer cross-repo edges from source imports matching another repo's package
        self.conn.execute("DELETE FROM repo_deps WHERE dep_type = 'import'")
        imp_rows = self.conn.execute(
            "SELECT DISTINCT repo, target FROM imports"
        ).fetchall()
        for row in imp_rows:
            src_repo = row["repo"]
            target_imp = row["target"].strip()
            if not target_imp or target_imp.startswith("."):
                continue
            candidates = [target_imp.lower()]
            if "/" in target_imp:
                parts = target_imp.split("/")
                candidates.append(parts[0].lower())
                if len(parts) >= 3:
                    candidates.append("/".join(parts[:3]).lower())
            if "." in target_imp:
                candidates.append(target_imp.split(".")[0].lower())
            if "::" in target_imp:
                candidates.append(target_imp.split("::")[0].lower())

            for cand in candidates:
                matched = pkg_to_repo.get(cand)
                if matched and matched != src_repo:
                    self.conn.execute(
                        """
                        INSERT OR IGNORE INTO repo_deps
                            (source_repo, target_package, target_repo, dep_type, manifest_path)
                        VALUES (?, ?, ?, 'import', '')
                        """,
                        (src_repo, target_imp, matched),
                    )
                    linked += 1
                    break
        return linked

    def commit(self) -> None:
        self.conn.commit()

    def list_repos(self) -> list[dict[str, Any]]:
        rows = self.conn.execute(
            """
            SELECT
                r.name,
                r.root_path,
                r.indexed_at,
                r.package_names_json,
                COUNT(DISTINCT f.id) AS file_count,
                COALESCE(SUM(f.line_count), 0) AS total_lines,
                (SELECT COUNT(*) FROM symbols s WHERE s.repo = r.name) AS symbol_count
            FROM repos r
            LEFT JOIN files f ON f.repo = r.name
            GROUP BY r.name
            ORDER BY r.name
            """
        ).fetchall()
        result: list[dict[str, Any]] = []
        for row in rows:
            langs = self.conn.execute(
                """
                SELECT language, COUNT(*) AS cnt
                FROM files WHERE repo = ?
                GROUP BY language ORDER BY cnt DESC
                """,
                (row["name"],),
            ).fetchall()
            result.append(
                {
                    "name": row["name"],
                    "root_path": row["root_path"],
                    "indexed_at": row["indexed_at"],
                    "packages": json.loads(row["package_names_json"]),
                    "file_count": row["file_count"],
                    "total_lines": row["total_lines"],
                    "symbol_count": row["symbol_count"],
                    "languages": {r["language"]: r["cnt"] for r in langs},
                }
            )
        return result

    def find_symbol(
        self,
        name: str,
        kind: str | None = None,
        repo: str | None = None,
        language: str | None = None,
        exact: bool = False,
        limit: int = 50,
    ) -> list[dict[str, Any]]:
        clauses = ["name = ?" if exact else "name LIKE ?"]
        params: list[Any] = [name if exact else f"%{name}%"]
        if kind:
            clauses.append("kind = ?")
            params.append(kind)
        if repo:
            clauses.append("repo = ?")
            params.append(repo)
        if language:
            clauses.append("language = ?")
            params.append(language)
        params.append(limit)
        sql = f"""
            SELECT repo, rel_path, language, name, qualified_name, kind,
                   parent_name, start_line, end_line, signature
            FROM symbols
            WHERE {' AND '.join(clauses)}
            ORDER BY CASE WHEN name = ? THEN 0 ELSE 1 END, repo, rel_path, start_line
            LIMIT ?
        """
        # Insert exact-match priority parameter right before limit
        params.insert(-1, name)
        rows = self.conn.execute(sql, params).fetchall()
        return [dict(r) for r in rows]

    def find_references(
        self,
        symbol_name: str,
        repo: str | None = None,
        limit: int = 100,
    ) -> list[dict[str, Any]]:
        clauses = ["symbol_name = ?"]
        params: list[Any] = [symbol_name]
        if repo:
            clauses.append("repo = ?")
            params.append(repo)
        params.append(limit)
        rows = self.conn.execute(
            f"""
            SELECT repo, rel_path, symbol_name, line, context
            FROM symbol_refs
            WHERE {' AND '.join(clauses)}
            ORDER BY repo, rel_path, line
            LIMIT ?
            """,
            params,
        ).fetchall()
        return [dict(r) for r in rows]

    def get_file_outline(self, repo: str, rel_path: str) -> list[dict[str, Any]]:
        rows = self.conn.execute(
            """
            SELECT name, qualified_name, kind, parent_name, start_line, end_line, signature
            FROM symbols
            WHERE repo = ? AND rel_path = ?
            ORDER BY start_line, id
            """,
            (repo, rel_path),
        ).fetchall()
        return [dict(r) for r in rows]

    def get_file_imports(self, repo: str, rel_path: str | None = None) -> list[dict[str, Any]]:
        if rel_path:
            rows = self.conn.execute(
                """
                SELECT repo, rel_path, language, target, alias, line
                FROM imports
                WHERE repo = ? AND rel_path = ?
                ORDER BY line
                """,
                (repo, rel_path),
            ).fetchall()
        else:
            rows = self.conn.execute(
                """
                SELECT repo, rel_path, language, target, alias, line
                FROM imports
                WHERE repo = ?
                ORDER BY rel_path, line
                """,
                (repo,),
            ).fetchall()
        return [dict(r) for r in rows]

    def get_repo_dependency_graph(
        self,
        repo: str | None = None,
        include_external: bool = False,
    ) -> dict[str, Any]:
        clauses: list[str] = []
        params: list[Any] = []
        if not include_external:
            clauses.append("target_repo IS NOT NULL")
        if repo:
            clauses.append("(source_repo = ? OR target_repo = ?)")
            params.extend([repo, repo])

        where = f"WHERE {' AND '.join(clauses)}" if clauses else ""
        rows = self.conn.execute(
            f"""
            SELECT source_repo, target_package, target_repo, dep_type, manifest_path
            FROM repo_deps
            {where}
            ORDER BY source_repo, target_package
            """,
            params,
        ).fetchall()

        edges = [dict(r) for r in rows]
        dependents: list[str] = []
        dependencies: list[str] = []
        if repo:
            dependents = sorted({e["source_repo"] for e in edges if e["target_repo"] == repo})
            dependencies = sorted(
                {e["target_repo"] or e["target_package"] for e in edges if e["source_repo"] == repo}
            )
        return {
            "repo": repo,
            "edges": edges,
            "dependencies": dependencies,
            "reverse_dependents": dependents,
        }
