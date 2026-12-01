from __future__ import annotations

import hashlib
import os
import time
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path
from typing import Any

from heimdall.models import ParsedFile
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


def _parse_file_task(
    task: tuple[str, str, str, int, int, str | None],
) -> tuple[str, str, int, int, str, str | None, ParsedFile | None]:
    """Read, hash, and Tree-sitter parse a single file in a worker process."""
    fpath_str, rel_path, lang, size_bytes, mtime_ns, prev_sha = task
    try:
        raw = Path(fpath_str).read_bytes()
        if b"\x00" in raw[:4096]:
            return ("skip", rel_path, size_bytes, mtime_ns, "", None, None)
        digest = hashlib.sha256(raw).hexdigest()
        if prev_sha is not None and prev_sha == digest:
            return ("unchanged_hash", rel_path, size_bytes, mtime_ns, digest, None, None)
        content = raw.decode("utf-8", errors="replace")
        parsed = parse_source(lang, content)
        return ("parsed", rel_path, size_bytes, mtime_ns, digest, content, parsed)
    except Exception:
        return ("error", rel_path, size_bytes, mtime_ns, "", None, None)


class RepoIndexer:
    def __init__(
        self,
        store: HeimdallStore,
        skip_dirs: set[str] | None = None,
        workers: int = 1,
    ) -> None:
        self.store = store
        self.skip_dirs = skip_dirs if skip_dirs is not None else set(DEFAULT_SKIP_DIRS)
        self.workers = max(1, workers)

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
        pending_tasks: list[tuple[str, str, str, int, int, str | None]] = []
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

                pending_tasks.append(
                    (
                        str(fpath),
                        rel_path,
                        lang,
                        st.st_size,
                        st.st_mtime_ns,
                        prev[2] if prev is not None else None,
                    )
                )

        if self.workers > 1 and len(pending_tasks) >= 32:
            with ProcessPoolExecutor(max_workers=self.workers) as pool:
                results_iter = pool.map(_parse_file_task, pending_tasks, chunksize=16)
                for status, rel_path, size_bytes, mtime_ns, digest, content, parsed in results_iter:
                    if status == "parsed" and content is not None and parsed is not None:
                        self.store.upsert_file(
                            repo=name,
                            rel_path=rel_path,
                            size_bytes=size_bytes,
                            mtime_ns=mtime_ns,
                            sha256=digest,
                            content=content,
                            parsed=parsed,
                            is_new=(rel_path not in existing),
                        )
                        indexed_files += 1
                    elif status == "unchanged_hash":
                        self.store.conn.execute(
                            "UPDATE files SET mtime_ns = ?, size_bytes = ? WHERE repo = ? AND rel_path = ?",
                            (mtime_ns, size_bytes, name, rel_path),
                        )
                        skipped_files += 1
                    elif status == "error":
                        error_files += 1
        else:
            for task in pending_tasks:
                status, rel_path, size_bytes, mtime_ns, digest, content, parsed = _parse_file_task(
                    task
                )
                if status == "parsed" and content is not None and parsed is not None:
                    self.store.upsert_file(
                        repo=name,
                        rel_path=rel_path,
                        size_bytes=size_bytes,
                        mtime_ns=mtime_ns,
                        sha256=digest,
                        content=content,
                        parsed=parsed,
                    )
                    indexed_files += 1
                elif status == "unchanged_hash":
                    self.store.conn.execute(
                        "UPDATE files SET mtime_ns = ?, size_bytes = ? WHERE repo = ? AND rel_path = ?",
                        (mtime_ns, size_bytes, name, rel_path),
                    )
                    skipped_files += 1
                elif status == "error":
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
            "workers": self.workers,
            "total_elapsed_ms": round((time.perf_counter() - t0) * 1000, 2),
        }
