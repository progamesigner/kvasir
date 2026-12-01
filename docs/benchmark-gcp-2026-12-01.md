# GCP 大規模多 Repo 索引與 Zoekt 對照壓測報告（2026-12-01）

這份報告記錄 `heimdall` 在真實 14 個多語言開源專案（共 **10,266 個原始碼檔案、1,504,425 行程式碼、73,850 個 AST 符號**）上的冷／熱索引耗時、跨 Repo 相依圖譜解析結果，以及內建 SQLite FTS5 與 Zoekt（`zoekt-webserver -rpc`）的檢索對照表現。

## 測試環境與語料規模

- **機器規格**：GCP `c3d-standard-8`（8 vCPU AMD Genoa、32 GB RAM、50 GB `pd-balanced`、`asia-east1-b`、Ubuntu 24.04 LTS）
- **Zoekt 版本**：`github.com/sourcegraph/zoekt`（Go 1.26.11 編譯，透過 `zoekt-git-index` 平行建索引，`zoekt-webserver -rpc` 提供 `/api/search`）
- **語料清單（14 個真實多語言開源 Repo，shallow clone `--depth 1`）**：

| Repo | 檔案數 | 行數 | AST 符號數 | 語言分布 |
| :--- | ---: | ---: | ---: | :--- |
| `pydantic` | 3,313 | 264,937 | 21,033 | Python (3,163), Rust (145), JS (5) |
| `vitest` | 2,520 | 238,494 | 6,785 | TS (2,243), JS (271), TSX (6) |
| `mcp-ts-sdk` | 794 | 209,022 | 5,032 | TS (755), JS (39) |
| `tokio` | 816 | 192,196 | 9,205 | Rust (816) |
| `fastapi` | 1,237 | 136,795 | 7,436 | Python (1,233), JS (4) |
| `pytest` | 274 | 119,222 | 7,490 | Python (274) |
| `zod` | 521 | 104,605 | 4,258 | TS (479), TSX (34), JS (8) |
| `ripgrep` | 105 | 58,530 | 3,455 | Rust (105) |
| `prometheus-client-go` | 165 | 51,057 | 1,722 | Go (165) |
| `serde` | 208 | 42,625 | 2,718 | Rust (208) |
| `gin` | 99 | 24,556 | 1,554 | Go (99) |
| `etcd-raft` | 89 | 23,640 | 1,027 | Go (89) |
| `hashicorp-raft` | 65 | 20,993 | 894 | Go (65) |
| `httpx` | 60 | 17,753 | 1,241 | Python (60) |
| **總計** | **10,266** | **1,504,425** | **73,850** | Python / Go / Rust / TS / TSX / JS |

## 索引效能與磁碟占用

| 項目 | 耗時 | 磁碟大小 | 備註 |
| :--- | ---: | ---: | :--- |
| Heimdall 首次全量索引（Tree-sitter + SQLite + FTS5） | 159.79 s | 180.92 MB | 單行程 Python 逐檔解析 AST 並寫入 SQLite WAL |
| Heimdall 增量重掃（無檔案變更） | **0.64 s** | 180.92 MB | 透過 `(mtime_ns, size_bytes)` 跳過未變更檔案，快 250 倍 |
| Zoekt 平行索引（`zoekt-git-index` × 14） | **2.22 s** | 232.54 MB | 8 核平行建立 trigram shard |

## 全文與正規表示式檢索：SQLite FTS5 vs Zoekt

每個查詢跑 15 次取 P50／P95（回傳上限 50 筆）：

### 字面關鍵字檢索（Literal）

| 查詢詞 | SQLite P50 (ms) | SQLite P95 (ms) | SQLite 命中 | Zoekt P50 (ms) | Zoekt P95 (ms) | Zoekt 命中 |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| `AppendEntries` | 1.12 | 1.71 | 50 | 32.74 | 67.05 | 50 |
| `BaseModel` | 3.08 | 5.51 | 50 | 15.33 | 22.38 | 50 |
| `AsyncClient` | 1.81 | 2.15 | 50 | 14.41 | 21.98 | 50 |
| `JoinHandle` | 1.82 | 2.29 | 50 | 14.70 | 21.00 | 50 |

### 正規表示式檢索（Regex）

| 正規表示式 | SQLite P50 (ms) | SQLite 命中 | Zoekt P50 (ms) | Zoekt 命中 |
| :--- | ---: | ---: | ---: | ---: |
| `func\s+[A-Z]\w+Handler\(` | 9.70 | 0（受限前 500 檔掃描） | **15.29** | **14** |
| `class\s+Base[A-Za-z]+\(` | 9.99 | 2（受限前 500 檔掃描） | **27.16** | **27** |
| `pub\s+async\s+fn\s+\w+\(` | 13.08 | 50 | **18.08** | **50** |

> Zoekt 單次引擎內部搜尋時間僅約 `0.19 ms`（實測 `Duration: 189150 ns`），目前從 Python 端量到的 `14–27 ms` 主要是每次呼叫 `httpx.post()` 重新建立 TCP 連線與 JSON 反序列化的開銷，後續改用長連線 `httpx.Client` 即可大幅壓低。

## AST 符號、呼叫參考與跨 Repo 相依圖譜

| 查詢 | 結果數 | P50 (ms) | P95 (ms) |
| :--- | ---: | ---: | ---: |
| `find_symbol("BaseModel", exact=True)` | 13 | **0.05** | 0.19 |
| `find_symbol("JoinHandle")`（子字串模糊查） | 3 | 9.20 | 10.10 |
| `find_references("AppendEntries")` | 18 | **0.04** | 0.13 |
| `get_dependency_graph()`（全部跨 Repo 邊） | 51 | **0.16** | 0.26 |

Heimdall 在這 14 個真實 Repo 之間自動解析出 **51 條跨 Repo 相依邊**，反向影響範圍查詢結果與真實生態完全一致：
- **誰依賴 `pydantic`**：`["fastapi"]`
- **誰依賴 `serde`**：`["pydantic", "ripgrep", "tokio"]`
- **誰依賴 `httpx`**：`["fastapi", "pydantic"]`

## 工程結論

1. **雙引擎分工很明確**：
   - 精確符號定義、呼叫點與跨 Repo 相依圖譜交給 **Tree-sitter + SQLite**，百萬行等級查詢都落在 `0.04–0.16 ms`。
   - 複雜正規表示式與跨十幾個以上大型 Repo 的全文檢索交給 **Zoekt**，trigram 索引能在 2 秒內建完 150 萬行，且不會像 SQLite FTS5 在無錨點 regex 時面臨掃描上限漏檢。
2. **啟動 Zoekt 的必要參數**：`zoekt-webserver` 必須加上 `-rpc` 才會開啟 `/api/search` JSON 介面，否則會回 404（Heimdall 已實作自動退回 SQLite FTS5 保底）。
3. **後續最佳化方向**：
   - Heimdall 初次冷索引目前是單行程（159 秒），改成 `ProcessPoolExecutor` 平行解析 Tree-sitter 再批次寫入 SQLite，預期在 8 核可壓到 25 秒內。
   - `CodeSearcher` 改用共用的 `httpx.Client`（HTTP keep-alive），可把 Zoekt 端到端查詢從 ~15 ms 壓到 2 ms 以內。
