from __future__ import annotations

import hashlib
import os
import time
from pathlib import Path
from typing import Any

from heimdall.parser import detect_language, parse_manifests, parse_source
from heimdall.store import HeimdallStore

DEFAULT_SKIP_DIRS = {
    ".git",
    ".worktrees",
    ".venv",
    "venv",
    "node_modules",
    "target",
    "dist",
    "build",
    "__pycache__",
    ".pytest_cache",
    ".ruff_cache",
    ".mypy_cache",
    ".next",
    ".nuxt",
    "vendor",
    "coverage",
    ".cache",
}

MAX_FILE_BYTES = 1_048_576  # 1 MiB


class RepoIndexer:
    def __init__(self, store: HeimdallStore, skip_dirs: set[str] | None = None) -> None:
        self.store = store
        self.skip_dirs = skip_dirs if skip_dirs is not None else set(DEFAULT_SKIP_DIRS)

    def index_repo(self, repo_path: str | Path, repo_name: str | None = None) -> dict[str, Any]:
        t0 = time.perf_counter()
        root = Path(repo_path).resolve()
        if not root.is_dir():
            raise FileNotFoundError(f"Repository path does not exist: {root}")
        name = repo_name or root.name

        manifest_info = parse_manifests(root, self.skip_dirs)
        self.store.upsert_repo(name, str(root), manifest_info.package_names)
        self.store.replace_repo_deps(name, manifest_info.dependencies)

        existing = self.store.get_repo_files(name)
        seen_paths: set[str] = set()
        indexed_files = 0
        skipped_files = 0
        error_files = 0

        for dirpath, dirnames, filenames in os.walk(root):
            dirnames[:] = [d for d in dirnames if d not in self.skip_dirs]
            for fname in filenames:
                fpath = Path(dirpath) / fname
                lang = detect_language(fpath)
                if lang is None:
                    continue
                try:
                    st = fpath.stat()
                except OSError:
                    continue
                if st.st_size > MAX_FILE_BYTES:
                    continue

                rel_path = str(fpath.relative_to(root))
                seen_paths.add(rel_path)

                prev = existing.get(rel_path)
                if prev is not None and prev[0] == st.st_mtime_ns and prev[1] == st.st_size:
                    skipped_files += 1
                    continue

                try:
                    raw = fpath.read_bytes()
                    if b"\x00" in raw[:4096]:
                        continue
                    digest = hashlib.sha256(raw).hexdigest()
                    if prev is not None and prev[2] == digest:
                        self.store.conn.execute(
                            "UPDATE files SET mtime_ns = ?, size_bytes = ? WHERE repo = ? AND rel_path = ?",
                            (st.st_mtime_ns, st.st_size, name, rel_path),
                        )
                        skipped_files += 1
                        continue
                    content = raw.decode("utf-8", errors="replace")
                    parsed = parse_source(lang, content)
                    self.store.upsert_file(
                        repo=name,
                        rel_path=rel_path,
                        size_bytes=st.st_size,
                        mtime_ns=st.st_mtime_ns,
                        sha256=digest,
                        content=content,
                        parsed=parsed,
                    )
                    indexed_files += 1
                except Exception:
                    error_files += 1

        deleted_files = 0
        for old_path in set(existing) - seen_paths:
            self.store.delete_file(name, old_path)
            deleted_files += 1

        self.store.commit()
        return {
            "repo": name,
            "root_path": str(root),
            "indexed_files": indexed_files,
            "skipped_files": skipped_files,
            "deleted_files": deleted_files,
            "error_files": error_files,
            "packages": sorted(set(manifest_info.package_names)),
            "elapsed_ms": round((time.perf_counter() - t0) * 1000, 2),
        }

    def index_many(self, repo_paths: list[str | Path]) -> dict[str, Any]:
        t0 = time.perf_counter()
        results = [self.index_repo(p) for p in repo_paths]
        linked_edges = self.store.resolve_cross_repo_deps()
        self.store.commit()
        return {
            "repos": results,
            "cross_repo_edges_linked": linked_edges,
            "total_elapsed_ms": round((time.perf_counter() - t0) * 1000, 2),
        }
