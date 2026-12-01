from __future__ import annotations

import base64
import os
import re
from typing import Any

import httpx

from heimdall.models import SearchHit
from heimdall.store import HeimdallStore

_TOKEN_RE = re.compile(r"[A-Za-z0-9_]{3,}")


class CodeSearcher:
    def __init__(self, store: HeimdallStore, zoekt_url: str | None = None) -> None:
        self.store = store
        self.zoekt_url = (zoekt_url or os.environ.get("HEIMDALL_ZOEKT_URL") or "").rstrip("/")
        self._http: httpx.Client | None = (
            httpx.Client(base_url=self.zoekt_url, timeout=5.0) if self.zoekt_url else None
        )

    def close(self) -> None:
        if self._http is not None:
            self._http.close()

    def search(
        self,
        query: str,
        repo: str | None = None,
        language: str | None = None,
        regex: bool = False,
        case_sensitive: bool = False,
        limit: int = 50,
    ) -> list[dict[str, Any]]:
        if self.zoekt_url:
            try:
                hits = self._search_zoekt(query, repo, language, regex, case_sensitive, limit)
                return [self._hit_dict(h) for h in hits]
            except Exception:
                # Fall back to built-in SQLite FTS5 when Zoekt is unavailable.
                pass
        hits = self._search_sqlite(query, repo, language, regex, case_sensitive, limit)
        return [self._hit_dict(h) for h in hits]

    def _search_zoekt(
        self,
        query: str,
        repo: str | None,
        language: str | None,
        regex: bool,
        case_sensitive: bool,
        limit: int,
    ) -> list[SearchHit]:
        parts = [query if regex else re.escape(query)]
        if repo:
            parts.append(f"repo:^{re.escape(repo)}$")
        if language:
            parts.append(f"lang:{language}")
        if case_sensitive:
            parts.append("case:yes")
        payload = {"Q": " ".join(parts), "Opts": {"MaxDocDisplayCount": limit}}
        if self._http is not None:
            resp = self._http.post("/api/search", json=payload)
        else:
            resp = httpx.post(f"{self.zoekt_url}/api/search", json=payload, timeout=5.0)
        resp.raise_for_status()
        data = resp.json()

        hits: list[SearchHit] = []
        for fmatch in (data.get("Result") or {}).get("Files") or []:
            repo_name = fmatch.get("Repository", "")
            rel_path = fmatch.get("FileName", "")
            lang = (fmatch.get("Language") or "").lower()
            for lm in fmatch.get("LineMatches") or []:
                raw_line = lm.get("Line", "")
                try:
                    snippet = base64.b64decode(raw_line).decode("utf-8", errors="replace").strip()
                except Exception:
                    snippet = str(raw_line).strip()
                hits.append(
                    SearchHit(
                        repo=repo_name,
                        rel_path=rel_path,
                        language=lang,
                        line=int(lm.get("LineNumber", 0)),
                        snippet=snippet[:200],
                        backend="zoekt",
                    )
                )
                if len(hits) >= limit:
                    return hits
        return hits

    def _search_sqlite(
        self,
        query: str,
        repo: str | None,
        language: str | None,
        regex: bool,
        case_sensitive: bool,
        limit: int,
    ) -> list[SearchHit]:
        flags = 0 if case_sensitive else re.IGNORECASE
        pattern = re.compile(query if regex else re.escape(query), flags)

        clauses: list[str] = []
        params: list[Any] = []
        if repo:
            clauses.append("repo = ?")
            params.append(repo)
        if language:
            clauses.append("language = ?")
            params.append(language)

        # Extract literal tokens to pre-filter candidate files via FTS5.
        fts_tokens = _extract_fts_tokens(query, regex)
        if fts_tokens:
            fts_expr = " AND ".join(f'"{tok}"' for tok in fts_tokens[:5])
            clauses.append("file_fts MATCH ?")
            params.append(fts_expr)

        where = f"WHERE {' AND '.join(clauses)}" if clauses else ""
        sql = f"SELECT repo, rel_path, language, content FROM file_fts {where} LIMIT 500"
        rows = self.store.conn.execute(sql, params).fetchall()

        hits: list[SearchHit] = []
        for row in rows:
            content = row["content"]
            for idx, line_text in enumerate(content.splitlines(), start=1):
                if pattern.search(line_text):
                    hits.append(
                        SearchHit(
                            repo=row["repo"],
                            rel_path=row["rel_path"],
                            language=row["language"],
                            line=idx,
                            snippet=line_text.strip()[:200],
                            backend="sqlite",
                        )
                    )
                    if len(hits) >= limit:
                        return hits
        return hits

    @staticmethod
    def _hit_dict(h: SearchHit) -> dict[str, Any]:
        return {
            "repo": h.repo,
            "rel_path": h.rel_path,
            "language": h.language,
            "line": h.line,
            "snippet": h.snippet,
            "backend": h.backend,
        }


def _extract_fts_tokens(query: str, regex: bool) -> list[str]:
    if not regex:
        return list(dict.fromkeys(_TOKEN_RE.findall(query)))
    # Only use literal tokens for simple regexes without top-level alternation.
    if "|" in query or "[" in query or "?" in query or "*" in query:
        return []
    return list(dict.fromkeys(_TOKEN_RE.findall(query)))
