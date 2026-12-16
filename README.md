# Kvasir

跨 Repo 程式碼語法樹（AST）索引、相依圖譜與搜尋 MCP Server（Python）。

## 架構

- **語法樹解析（Tree-sitter）**：支援 Python、Go、Rust、TypeScript、TSX、JavaScript，自動萃取函式、方法、類別、struct、interface、trait、型別別名、import 與呼叫參考。
- **增量索引與結構化儲存（SQLite + FTS5）**：單機免外部服務即可運作，透過 `(mtime_ns, size_bytes, sha256)` 跳過未修改檔案，並自動清理已刪除檔案。
- **跨 Repo 相依圖譜**：解析 `pyproject.toml`、`go.mod`、`Cargo.toml`、`package.json` 以及原始碼 import，建立跨 Repo 相依邊與反向影響範圍（`reverse_dependents`）。
- **可選 Zoekt 加速**：設定 `KVASIR_ZOEKT_URL` 後，`search_code` 會優先走 Zoekt HTTP API（`/api/search`）做毫秒級正規表示式檢索，連不上時自動退回內建 SQLite FTS5。
- **MCP Server（stdio）**：直接供 AI 開發工具呼叫。

## MCP 工具清單

| 工具 | 用途 |
| :--- | :--- |
| `list_repos` | 列出已索引的 Repo、語言分布、檔案數、行數、符號數與套件名稱 |
| `index_repos` | 增量索引指定本機 Repo 目錄並更新跨 Repo 相依連結 |
| `search_code` | 跨 Repo 全文或正規表示式程式碼搜尋（Zoekt 優先，內建 SQLite FTS5 保底） |
| `find_symbol` | 依名稱、種類（`function`/`method`/`class`/`struct`/`interface`/`trait`/`type`）、Repo 或語言查找符號定義 |
| `find_references` | 跨檔案與跨 Repo 查找符號呼叫點 |
| `get_file_outline` | 取得單一檔案的 AST 符號大綱與行號區間 |
| `get_dependency_graph` | 查詢跨 Repo 相依圖譜、反向依賴者，或單一檔案的 import 清單 |

## 快速開始

```bash
uv sync

# 索引多個 Repo
uv run kvasir index ~/workspaces/lab-realtime-sync ~/workspaces/lab-consensus

# 查看統計與查詢
uv run kvasir stats
uv run kvasir symbol RaftNode
uv run kvasir search "AppendEntries" --lang go
uv run kvasir graph

# 啟動 MCP Server（stdio）
uv run kvasir serve
```

## 環境變數

- `KVASIR_DB_PATH`：SQLite 索引檔路徑（預設 `~/.cache/kvasir/index.db`）
- `KVASIR_ZOEKT_URL`：可選的 Zoekt webserver 位址（例如 `http://127.0.0.1:6070`）

## 授權條款

Kvasir 的原始碼與文件採用 [Apache 授權條款 2.0 版](LICENSE)。第三方元件各自適用原有的授權條款。

Copyright (c) 2026 Yang Sheng Han
