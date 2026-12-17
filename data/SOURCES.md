# 資料來源與授權登記表

HiIme 以 MIT 授權發佈。任何放進 repo 的資料檔（詞庫、字表、測試資料）都要先登記在這裡，並寫明出處與授權。第三方聲明全文見根目錄 `NOTICE`。

## 已登記／預計使用

| 資料 | 來源 | 授權 | 狀態 | 備註 |
|---|---|---|---|---|
| `data/bpmf/mcbopomofo-data.txt` | McBopomofo 3.1.1 發行版 `McBopomofo-Installer-3.1.1.zip` 內 `McBopomofo.app/Contents/Resources/data.txt`（https://github.com/openvanilla/McBopomofo/releases/tag/3.1.1 ，tag 指向 commit `f5ba010ce8795d283ee336ca7d16380f200bd2ec`） | MIT（Copyright (c) 2011-2026 Mengjuei Hsieh et al.，已核對該 commit 的 `LICENSE.txt`） | 已使用（注音引擎） | 原檔未修改（SHA-256 `0deae7b7c1dcde1d7a30d139e7068543e0c0e7112e944b63eb52947bca1db7ac`）；上游 repo 的 `Source/Data` 不含預建檔（`data.txt` 由其 Python 建置腳本產生且被 gitignore），因此取自官方發行版，未執行任何上游腳本。多字詞部分衍生自 libtabe `tsi.src`（BSD），依據為上游 tag 3.1.1 的 `Source/Data/README.md` 原文（兩行，逐字）：`BPMFMappings.txt      Multi-character phrases (2-6 chars)` 與 `Originally simplified from tsi.src of libtabe (BSD Licensed) with modifications`；上游未附 libtabe 授權全文。上線前向作者或 wiki 確認原始資料出處，並補上 libtabe 授權全文 |
| libtabe 詞表（`tsi.src`） | 經 McBopomofo `BPMFMappings.txt` 間接納入 `data/bpmf/mcbopomofo-data.txt` | BSD（上游原文只寫「BSD Licensed」，條款版本與著作權行待取得授權全文後確認） | 間接使用（經 McBopomofo） | 標示出處；不使用中研院語料詞頻；授權全文上線前待補 |
| `tests/fixtures/toy.cin` | 本專案自製 | MIT | 已使用（.cin 引擎測試） | 玩具字根表，只供測試，不含任何真實字根表內容 |

## 可用（需標示出處，目前未使用）

| 來源 | 授權 | 條件 |
|---|---|---|
| librime | BSD-3-Clause | 只參考引擎概念；不引入其 schema 資料（各 schema 授權不同） |
| Microsoft Windows-classic-samples（TSF 範例） | MIT | Windows 階段作為 TSF 骨架參考 |
| CNS11643 全字庫 | 政府資料開放授權條款 第1版（OGDv1） | 標示出處 |

## 避免（不複製程式或資料）

| 來源 | 授權 | 原因 |
|---|---|---|
| vChewing（程式與唯音詞庫） | MulanPSL-2.0（舊版 MIT-NTL）；詞頻來自 NAER | 授權不相容，且 NAER 資料限非商業 |
| libchewing／Rust crate `chewing` | LGPL-2.1（二手資訊，未查原始檔） | 不連結、不複製資料 |
| Squirrel、Weasel（Rime 前端） | GPL-3.0 | 不閱讀、不參考程式碼，避免衍生爭議 |
| PIME | LGPL | 只參考公開的 TSF 文件 |
| 教育部重編國語辭典 | CC BY-ND 3.0 | 禁止改作 |
| 嘸蝦米字根表 | 行易公司專有 | 查無開源授權，見下節 |

## 字根表（含嘸蝦米）政策

- **repo 不隨附任何嘸蝦米字根表**，文件與測試也不放任何片段。
- HiIme 提供通用的 `.cin` 字根表引擎，使用者自行匯入已合法取得的表（例如購買嘸蝦米時附的表）。
- 測試只使用本專案自製的玩具 `.cin`。
- 產品名稱與 UI 不以「嘸蝦米」作為品牌，只寫「相容 .cin 字根表輸入法」。倉頡、行列、大易等也採相同做法。
