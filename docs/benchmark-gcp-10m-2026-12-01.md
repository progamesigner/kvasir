# GCP 千萬行等級（10M LOC）Heimdall 平行化與 Zoekt Keep-Alive 壓測報告（2026-12-01）

這份報告記錄 `heimdall` 套用三項實戰最佳化後，在 GCP `c3d-standard-4`（4 vCPU、16 GB RAM、`asia-east1-b`）上索引 **6 個超大型多語言開源專案（共 36,013 檔、10,015,921 行、402,784 個 AST 符號）** 的效能數據。

## 本次最佳化項目

1. **修正 FTS5 刪除的 $O(N^2)$ 瓶頸**（[store.py](../src/heimdall/store.py)）：原本 `upsert_file` 每次寫入都執行 `DELETE FROM file_fts WHERE repo = ? AND rel_path = ?`，因兩欄皆為 `UNINDEXED` 而在萬檔規模觸發全表掃描（原本超過 45 分鐘仍未完成）；改為以 `files.id` 對應 `file_fts.rowid`（$O(\log N)$）並對新檔跳過刪除。
2. **多行程平行 Tree-sitter 解析**（[indexer.py](../src/heimdall/indexer.py)、[cli.py](../src/heimdall/cli.py)）：新增 `ProcessPoolExecutor`（`--workers`），平行解析原始碼 AST 後由主行程批次寫入 SQLite WAL。
3. **Zoekt HTTP Keep-Alive 長連線**（[search.py](../src/heimdall/search.py)）：改為共用 `httpx.Client`，消除每次查詢重建 TCP 連線的額外延遲。

## 千萬行測試語料（6 個大型 Repo）

| Repo | 檔案數 | 行數 | AST 符號數 | 主要語言 |
| :--- | ---: | ---: | ---: | :--- |
| `vscode` | 16,461 | 5,357,837 | 226,092 | TypeScript, TSX, Rust, JS |
| `kubernetes` | 13,978 | 4,021,522 | 136,300 | Go, Python |
| `pydantic` | 3,313 | 264,937 | 21,033 | Python, Rust, JS |
| `tokio` | 816 | 192,196 | 9,205 | Rust |
| `fastapi` | 1,237 | 136,804 | 7,436 | Python, JS |
| `serde` | 208 | 42,625 | 2,718 | Rust |
| **總計** | **36,013** | **10,015,921** | **402,784** | Go / TS / Python / Rust / JS |

## 索引與檢索實測結果

### 索引速度與體積

| 項目 | 耗時 | 磁碟大小 | 備註 |
| :--- | ---: | ---: | :--- |
| Heimdall 4 核平行冷索引（修正前 $O(N^2)$） | > 2,800 s（逾時中斷） | — | FTS5 無索引 DELETE 全表掃描 |
| Heimdall 4 核平行冷索引（修正後） | **85.73 s** | 1,540.08 MB | 約 116,800 行／秒 |
| Heimdall 增量重掃（36,013 檔無變更） | **2.69 s** | 1,540.08 MB | 比冷索引快 32 倍 |
| Zoekt 平行索引（`zoekt-git-index`） | **15.06 s** | 1,571.64 MB | Trigram shard 索引 |

### 全文與正規表示式檢索（SQLite FTS5 vs Keep-Alive Zoekt）

| 查詢 | SQLite P50 (ms) | SQLite 命中 | Keep-Alive Zoekt P50 (ms) | Zoekt P95 (ms) | Zoekt 命中 |
| :--- | ---: | ---: | ---: | ---: | ---: |
| `PodSpec`（字面） | 13.69 | 50 | **2.70** | 5.30 | 50 |
| `ITextModel`（字面） | 10.78 | 50 | **2.57** | 4.73 | 50 |
| `func\s+\([a-z]+\s+\*[A-Z]\w+Controller\)\s+\w+\(`（Regex） | 3.32 | 0（前 500 檔未命中） | **13.68** | 20.54 | **50** |

### AST 精確符號與呼叫參考（402,784 符號庫）

| 查詢 | 結果數 | P50 (ms) | P95 (ms) |
| :--- | ---: | ---: | ---: |
| `find_symbol("PodSpec", exact=True)` | 8 | **0.03** | 0.22 |
| `find_symbol("ITextModel", exact=True)` | 2 | **0.02** | 0.04 |
| `find_references("NewForConfig")` | 100 | **1.58** | 2.09 |

## 結論

在 **1,001 萬行程式碼**等級下，修正 FTS5 刪除路徑並加入多行程解析後，Heimdall 只需 **85.7 秒**就能在 4 核上完成全量 AST＋全文索引、**2.69 秒**完成增量重掃；搭配開啟 HTTP Keep-Alive 的 Zoekt 後，千萬行全文搜尋端到端壓進 **2.5–2.7 ms**，精確符號定義查詢穩定維持在 **0.02–0.03 ms**，已具備導入真實大型多 Repo 開發環境的效能水準。
