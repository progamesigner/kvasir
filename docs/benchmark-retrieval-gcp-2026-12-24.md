# GCP stage8 檢索壓測報告：Kvasir 程式碼檢索與 Wiki FTS5 基準（2026-12-24）

這次壓測（job `stage8-retrieval-bench`）分成兩個互相獨立的部分，量的是不同的東西：

| | Part A | Part B |
| :--- | :--- | :--- |
| 受測對象 | **Kvasir**（Tree-sitter + SQLite FTS5） | **直接查詢 SQLite FTS5** 的 Wiki 資料庫，不經過 Kvasir（`summary.json` 標示「not Gungnir/Heimdall」） |
| 語料 | 3 個程式碼 Repo，66 檔、35,679 行 | 中文與英文維基百科 FTS5 資料庫 |
| 32 並發下的 P99 | `search_code` 526 ms、`find_symbol` 42 ms | 中文 9.5 秒、英文 98.4 秒 |

兩部分的語料、查詢路徑與資料量都不同，延遲數字不能互相比較，Part B 的結果也不代表 Kvasir 的效能。

Job 狀態為 `DONE`，總耗時 8,175 秒（約 2 小時 16 分），於 2026-12-24 03:37（臺灣時間）結束。

## 測試條件

- **並發**：32，每個 worker 查詢 200 次，每組並發測試共 6,400 次查詢。
- **呼叫方式**：Part A 在同一行程內呼叫 `search_code`／`find_symbol` 使用的 API，不含 MCP 封包處理的開銷。
- **Zoekt**：未啟用，所以 Part A 的全文檢索走的是內建 SQLite FTS5。
- **記憶體**：上限 24,576 MB；行程峰值 RSS 585.9 MB，行程樹取樣峰值 586.5 MB。
- **機器規格**：GCP `e2-highmem-8`（8 vCPU、64 GB RAM）、`us-west1-b`、350 GB 開機磁碟。磁碟類型沒有直接記錄；排程程式在未指定類型且容量超過 200 GB 時會用 `pd-standard`（以傳統硬碟為基礎），本次設定符合這個條件。
- **清除快取**：Part A 首次索引前、Part B 每個資料庫的冷查詢前，都會清除 OS page cache。

VM 規格來自排程器的 `state.json`，查詢方式來自啟動腳本 `jobs/stage8_retrieval_bench.sh`，兩者都在 `scheduler/gcp-300-driver/`，不在本 Repo，也不在 GCS 輸出裡。

下表的 QPS 是用「查詢數 ÷ 並發測試總時間（`wall_s`）」換算的，原始輸出沒有直接提供。原始輸出也沒有並發測試的 P50 與 P95。

## Part A：Kvasir（Tree-sitter + SQLite FTS5）

### 語料

| Repo | Commit | 檔案數 | 行數 | 符號數 | 語言（檔案數） |
| :--- | :--- | ---: | ---: | ---: | :--- |
| `muninn` | `5d4c4af` | 45 | 29,010 | 1,260 | Rust 45 |
| `lab-realtime-sync` | `af68dce` | 16 | 4,303 | 171 | Python 5、Go 5、TypeScript 4、Rust 2 |
| `lab-consensus` | `2c9e091` | 5 | 2,366 | 121 | Python 3、Rust 1、Go 1 |
| **總計** | | **66** | **35,679** | **1,552** | |

### 索引

以 8 個 worker 執行。三個 Repo 之間解析出的跨 Repo 相依邊是 0 條。

| 項目 | 耗時 | 實際重新索引／跳過 |
| :--- | ---: | :--- |
| 首次索引 | 1.470 s | 66／0 檔 |
| 無變更重掃 | 21.6 ms | 0／66 檔 |
| 有變更重掃 | 31.4 ms | 1／65 檔（在 `lab-consensus` 的一個 `.py` 檔尾端加一行註解） |

### 並發查詢

| API | 查詢數 | P99 (ms) | 最大值 (ms) | 總時間 (s) | 換算 QPS |
| :--- | ---: | ---: | ---: | ---: | ---: |
| `search_code` | 6,400 | 526.1 | 728.3 | 46.93 | 136 |
| `find_symbol` | 6,400 | 42.1 | 83.6 | 3.23 | 1,980 |

- `search_code` 輪流查 `import`、`return`、`class`、`error`、`function`、`struct`，每次最多回傳 50 筆。
- `find_symbol` 從索引取最多 100 個不重複的符號名稱輪流做精確查詢。
- 每個執行緒各自開一個資料庫連線。命中筆數沒有記錄。

## Part B：直接查詢 SQLite FTS5 的 Wiki 基準

兩個資料庫都執行同一句 SQL，依相關度排序後取前 20 筆：

```sql
SELECT rowid, rank FROM articles_fts WHERE articles_fts MATCH ? ORDER BY rank LIMIT 20
```

每個連線以唯讀模式開啟，cache 為 8,192 KiB，未啟用 mmap。「暖快取」是沿用冷查詢的連線，依序查 100 次；「並發」是 32 個執行緒各開一個連線。

| | 中文（`zh`） | 英文（`en`） |
| :--- | ---: | ---: |
| 資料庫大小 | 5.59 GiB（6,005,395,456 bytes） | 29.65 GiB（31,835,955,200 bytes） |
| 冷開啟後第一次查詢 | 58.8 s | 460.9 s |
| 暖快取 P99（單一連線） | 8.0 s | 34.8 s |
| 並發查詢數 | 6,400 | 6,400 |
| 並發 P99 | 9.5 s | 98.4 s |
| 並發最大值 | 11.3 s | 107.7 s |
| 並發總時間 | 461 s | 5,964 s（約 99 分鐘） |
| 換算 QPS | 13.9 | 1.07 |

查詢詞：

- 中文：`Taiwan`、`Japan`、`computer`、`science`、`history`、`water`、`台灣`、`日本`、`科學`、`歷史`
- 英文：`Taiwan`、`Japan`、`computer`、`science`、`history`、`water`

`gcp-job.log` 最後兩行把這兩個大小標在 `wikipedia_*.sqlite.zst` 檔名後面。數值與 `summary.json` 的資料庫大小相同，但比儲存區裡的 `.zst` 壓縮檔大，推測是解壓後的大小。

### 中文查詢詞的限制

儲存區裡的建庫腳本 `scripts/zim_to_fts5.py` 使用 `tokenize='unicode61'`。這個 tokenizer 會把連續的漢字當成同一個 token。在本機用 SQLite 實測，查「台灣」比對得到「台灣 是島嶼」，比對不到「台灣位於東亞」。

如果受測的中文資料庫就是用這支腳本建的（原始輸出無法確認），那麼中文查詢詞只會命中前後剛好有空白或標點的詞，召回率會很低。壓測沒有記錄命中筆數，所以中文的延遲數字不能當成「可用的中文全文檢索」的效能。

## 工程結論

1. **Kvasir 在這個小語料上索引很快**：66 檔首次索引約 1.5 秒，無變更重掃約 22 ms。語料只有 3.6 萬行，不能外推到大型 Repo。
2. **`search_code` 的尾端延遲值得追查**：語料這麼小，32 並發下 P99 仍有 526 ms，是 `find_symbol` 的 12.5 倍。可能原因是 `_search_sqlite` 取回候選檔案後在 Python 裡逐行比對，多執行緒又受 GIL 限制；這次壓測沒有做效能剖析，尚未證實。
3. **直接用 SQLite FTS5 查維基百科，以這次的設定無法即時回應**：單一連線的暖快取 P99 就有 8.0 秒（中文）與 34.8 秒（英文），32 並發下英文 P99 接近 100 秒、約每秒 1 次查詢。`ORDER BY rank` 必須替所有符合的列計分，加上磁碟很可能是 `pd-standard`，兩者都可能是原因，這次壓測沒有分開量測。
4. **下次壓測要補的資料**：把壓測腳本與機器規格寫進輸出、記錄每個查詢的命中筆數與 P50／P95、用 SSD 磁碟做對照，並比較有無 `ORDER BY rank` 的差異。中文資料庫要先確認 tokenizer，再決定是否改用 trigram（少於三個字的查詢詞仍需另外處理）或先斷詞。

## 原始資料

放在 [`raw/stage8-retrieval-bench/`](raw/stage8-retrieval-bench/)，內容與 GCS 上的 `outputs/stage8-retrieval-bench/` 相同：

- [`summary.json`](raw/stage8-retrieval-bench/summary.json)：本報告所有效能數字的來源。
- [`status.json`](raw/stage8-retrieval-bench/status.json)：Job 狀態與總耗時。
- [`gcp-job.log`](raw/stage8-retrieval-bench/gcp-job.log)：環境安裝紀錄與兩個 Wiki 資料庫的大小，不含任何延遲數字。
