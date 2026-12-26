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
- **機器規格**：原始輸出沒有記錄機型、磁碟類型與區域，壓測腳本也沒有一併保存。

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
| 有變更重掃 | 31.4 ms | 1／65 檔（變更的檔案在 `lab-consensus`） |

### 並發查詢

| API | 查詢數 | P99 (ms) | 最大值 (ms) | 總時間 (s) | 換算 QPS |
| :--- | ---: | ---: | ---: | ---: | ---: |
| `search_code` | 6,400 | 526.1 | 728.3 | 46.93 | 136 |
| `find_symbol` | 6,400 | 42.1 | 83.6 | 3.23 | 1,980 |

原始輸出沒有記錄這兩項用了哪些查詢詞、命中幾筆。

## Part B：直接查詢 SQLite FTS5 的 Wiki 基準

每個連線的 cache 為 8,192 KiB，未啟用 mmap。

| | 中文（`zh`） | 英文（`en`） |
| :--- | ---: | ---: |
| 資料庫大小 | 5.59 GiB（6,005,395,456 bytes） | 29.65 GiB（31,835,955,200 bytes） |
| 冷開啟後第一次查詢 | 58.8 s | 460.9 s |
| 暖快取 P99 | 8.0 s | 34.8 s |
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

如果受測的中文資料庫就是用這支腳本建的（原始輸出無法確認），那麼中文查詢詞只會命中前後剛好有空白或標點的詞，召回率會很低。原始輸出沒有記錄命中筆數，所以中文的延遲數字不能當成「可用的中文全文檢索」的效能。

## 工程結論

1. **Kvasir 在這個小語料上索引很快**：66 檔首次索引約 1.5 秒，無變更重掃約 22 ms。語料只有 3.6 萬行，不能外推到大型 Repo。
2. **`search_code` 的尾端延遲值得追查**：語料這麼小，32 並發下 P99 仍有 526 ms，是 `find_symbol` 的 12.5 倍。可能原因是 `_search_sqlite` 取回候選檔案後在 Python 裡逐行比對，多執行緒又受 GIL 限制；這次壓測沒有做效能剖析，尚未證實。
3. **直接用 SQLite FTS5 查維基百科，以這次的設定撐不住 32 並發**：英文資料庫的並發 P99 接近 100 秒，吞吐量約每秒 1 次查詢。這個結論只適用於本次的 schema、查詢方式與未記錄的硬體。
4. **下次壓測要補的資料**：壓測腳本與 SQL、機器規格、每個查詢的命中筆數、P50／P95，以及單一並發的對照組。中文資料庫要先確認 tokenizer，再決定是否改用 trigram（少於三個字的查詢詞仍需另外處理）或先斷詞。

## 原始資料

放在 [`raw/stage8-retrieval-bench/`](raw/stage8-retrieval-bench/)，內容與 GCS 上的 `outputs/stage8-retrieval-bench/` 相同：

- [`summary.json`](raw/stage8-retrieval-bench/summary.json)：本報告所有效能數字的來源。
- [`status.json`](raw/stage8-retrieval-bench/status.json)：Job 狀態與總耗時。
- [`gcp-job.log`](raw/stage8-retrieval-bench/gcp-job.log)：環境安裝紀錄與兩個 Wiki 資料庫的大小，不含任何延遲數字。
