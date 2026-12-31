DROP TABLE IF EXISTS repos;
DROP TABLE IF EXISTS files;
DROP TABLE IF EXISTS file_fts;
DROP TABLE IF EXISTS symbols;
DROP TABLE IF EXISTS imports;
DROP TABLE IF EXISTS symbol_refs;
DROP TABLE IF EXISTS repo_deps;

CREATE TABLE repos (
    name TEXT PRIMARY KEY,
    root_path TEXT NOT NULL,
    indexed_at REAL NOT NULL,
    package_names_json TEXT NOT NULL
);

CREATE TABLE files (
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

-- rowid is files.id: deleting by the UNINDEXED columns would scan the whole table.
-- Word characters must stay within the regex \w, or \b would not end an indexed word.
CREATE VIRTUAL TABLE file_fts USING fts5(
    repo UNINDEXED,
    rel_path UNINDEXED,
    language UNINDEXED,
    content,
    tokenize = "unicode61 categories 'L* Nd Nl' tokenchars '_'"
);

CREATE TABLE symbols (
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

CREATE TABLE imports (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo TEXT NOT NULL,
    rel_path TEXT NOT NULL,
    language TEXT NOT NULL,
    target TEXT NOT NULL,
    alias TEXT,
    line INTEGER NOT NULL
);

CREATE TABLE symbol_refs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo TEXT NOT NULL,
    rel_path TEXT NOT NULL,
    symbol_name TEXT NOT NULL,
    line INTEGER NOT NULL,
    context TEXT NOT NULL
);

CREATE TABLE repo_deps (
    source_repo TEXT NOT NULL,
    target_package TEXT NOT NULL,
    target_repo TEXT,
    dep_type TEXT NOT NULL,
    manifest_path TEXT NOT NULL,
    UNIQUE(source_repo, target_package, dep_type)
);

CREATE INDEX idx_symbols_name ON symbols(name);
CREATE INDEX idx_symbols_repo_path ON symbols(repo, rel_path);
CREATE INDEX idx_symbols_kind ON symbols(kind);
CREATE INDEX idx_imports_repo_path ON imports(repo, rel_path);
CREATE INDEX idx_imports_target ON imports(target);
CREATE INDEX idx_refs_symbol ON symbol_refs(symbol_name);
CREATE INDEX idx_refs_repo_path ON symbol_refs(repo, rel_path);
CREATE INDEX idx_repo_deps_target ON repo_deps(target_repo);
