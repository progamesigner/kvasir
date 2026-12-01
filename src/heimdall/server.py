from __future__ import annotations

import os
from pathlib import Path
from typing import Any

from mcp.server.mcpserver import MCPServer

from heimdall.indexer import RepoIndexer
from heimdall.search import CodeSearcher
from heimdall.store import HeimdallStore

DEFAULT_DB_PATH = Path.home() / ".cache" / "heimdall" / "index.db"


def create_server(
    db_path: str | Path | None = None,
    zoekt_url: str | None = None,
) -> MCPServer:
    resolved_db = Path(db_path or os.environ.get("HEIMDALL_DB_PATH") or DEFAULT_DB_PATH)
    store = HeimdallStore(resolved_db)
    indexer = RepoIndexer(store)
    searcher = CodeSearcher(store, zoekt_url=zoekt_url)

    mcp = MCPServer("heimdall")

    @mcp.tool()
    def list_repos() -> list[dict[str, Any]]:
        """List all indexed repositories with file counts, line counts, symbol counts, and packages."""
        return store.list_repos()

    @mcp.tool()
    def index_repos(paths: list[str]) -> dict[str, Any]:
        """Incrementally index one or more local repository directories and update cross-repo links."""
        return indexer.index_many(paths)

    @mcp.tool()
    def search_code(
        query: str,
        repo: str | None = None,
        language: str | None = None,
        regex: bool = False,
        case_sensitive: bool = False,
        limit: int = 50,
    ) -> list[dict[str, Any]]:
        """Search code across indexed repositories using Zoekt (if configured) or SQLite FTS5 + regex."""
        return searcher.search(
            query=query,
            repo=repo,
            language=language,
            regex=regex,
            case_sensitive=case_sensitive,
            limit=limit,
        )

    @mcp.tool()
    def find_symbol(
        name: str,
        kind: str | None = None,
        repo: str | None = None,
        language: str | None = None,
        exact: bool = False,
        limit: int = 50,
    ) -> list[dict[str, Any]]:
        """Find AST-extracted symbol definitions (function, method, class, struct, interface, trait, type)."""
        return store.find_symbol(
            name=name,
            kind=kind,
            repo=repo,
            language=language,
            exact=exact,
            limit=limit,
        )

    @mcp.tool()
    def find_references(
        symbol_name: str,
        repo: str | None = None,
        limit: int = 100,
    ) -> list[dict[str, Any]]:
        """Find cross-file and cross-repo call sites referencing a symbol name."""
        return store.find_references(symbol_name=symbol_name, repo=repo, limit=limit)

    @mcp.tool()
    def get_file_outline(repo: str, rel_path: str) -> list[dict[str, Any]]:
        """Return the AST symbol outline (functions, classes, methods, types) for a file."""
        return store.get_file_outline(repo=repo, rel_path=rel_path)

    @mcp.tool()
    def get_dependency_graph(
        repo: str | None = None,
        rel_path: str | None = None,
        include_external: bool = False,
    ) -> dict[str, Any]:
        """Return cross-repo dependency graph (with reverse dependents) or file-level imports."""
        if repo and rel_path:
            return {
                "repo": repo,
                "rel_path": rel_path,
                "imports": store.get_file_imports(repo=repo, rel_path=rel_path),
            }
        graph = store.get_repo_dependency_graph(repo=repo, include_external=include_external)
        if repo:
            graph["file_import_count"] = len(store.get_file_imports(repo=repo))
        return graph

    return mcp
