from __future__ import annotations

import argparse
import json
import os
import sys
from pathlib import Path

from heimdall.indexer import RepoIndexer
from heimdall.search import CodeSearcher
from heimdall.server import DEFAULT_DB_PATH, create_server
from heimdall.store import HeimdallStore


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="heimdall",
        description="Cross-repo code AST indexer, dependency graph, and search MCP server",
    )
    p.add_argument(
        "--db",
        default=os.environ.get("HEIMDALL_DB_PATH", str(DEFAULT_DB_PATH)),
        help="Path to SQLite index database",
    )
    p.add_argument(
        "--zoekt-url",
        default=os.environ.get("HEIMDALL_ZOEKT_URL"),
        help="Optional Zoekt webserver base URL (e.g. http://127.0.0.1:6070)",
    )

    sub = p.add_subparsers(dest="command", required=True)

    p_idx = sub.add_parser("index", help="Index one or more local repository directories")
    p_idx.add_argument("paths", nargs="+", help="Repository paths to index")
    p_idx.add_argument("--workers", type=int, default=os.cpu_count() or 1)

    sub.add_parser("stats", help="Show indexed repository statistics")

    p_search = sub.add_parser("search", help="Search code across indexed repositories")
    p_search.add_argument("query", help="Search string or regex")
    p_search.add_argument("--repo", default=None)
    p_search.add_argument("--lang", default=None)
    p_search.add_argument("--regex", action="store_true")
    p_search.add_argument("--case-sensitive", action="store_true")
    p_search.add_argument("--limit", type=int, default=30)

    p_sym = sub.add_parser("symbol", help="Find symbol definitions")
    p_sym.add_argument("name", help="Symbol name or substring")
    p_sym.add_argument("--kind", default=None)
    p_sym.add_argument("--repo", default=None)
    p_sym.add_argument("--lang", default=None)
    p_sym.add_argument("--exact", action="store_true")
    p_sym.add_argument("--limit", type=int, default=30)

    p_graph = sub.add_parser("graph", help="Show cross-repo dependency graph")
    p_graph.add_argument("--repo", default=None)
    p_graph.add_argument("--include-external", action="store_true")

    sub.add_parser("serve", help="Run the Heimdall MCP server over stdio")

    return p


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    db_path = Path(args.db)

    if args.command == "serve":
        mcp = create_server(db_path=db_path, zoekt_url=args.zoekt_url)
        mcp.run()
        return 0

    store = HeimdallStore(db_path)
    try:
        if args.command == "index":
            indexer = RepoIndexer(store, workers=args.workers)
            res = indexer.index_many(args.paths)
            print(json.dumps(res, indent=2, ensure_ascii=False))
        elif args.command == "stats":
            print(json.dumps(store.list_repos(), indent=2, ensure_ascii=False))
        elif args.command == "search":
            searcher = CodeSearcher(store, zoekt_url=args.zoekt_url)
            hits = searcher.search(
                query=args.query,
                repo=args.repo,
                language=args.lang,
                regex=args.regex,
                case_sensitive=args.case_sensitive,
                limit=args.limit,
            )
            print(json.dumps(hits, indent=2, ensure_ascii=False))
        elif args.command == "symbol":
            syms = store.find_symbol(
                name=args.name,
                kind=args.kind,
                repo=args.repo,
                language=args.lang,
                exact=args.exact,
                limit=args.limit,
            )
            print(json.dumps(syms, indent=2, ensure_ascii=False))
        elif args.command == "graph":
            graph = store.get_repo_dependency_graph(
                repo=args.repo,
                include_external=args.include_external,
            )
            print(json.dumps(graph, indent=2, ensure_ascii=False))
    finally:
        store.close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
