# HiIme 設計文件

## 0. 背景與目標

HiIme 是 MIT 授權、可在 macOS 和 Windows 上使用的中文輸入法，支援注音和字根表類輸入法（例如使用者自行匯入的嘸蝦米表）。

主要差異化功能：

- 把最近輸入的文字暫存一段時間（context cache）。
- 用指定的 AI 推論接下來要打的內容，按 Tab 帶入。
- 有多段或多個建議時，提供選擇與取捨的機制。
- 每種輸入法可以分別設定要用哪個 AI。
- 再加上翻譯、改寫等 AI 能力，讓使用者真的有收穫。

技術方向：

- 架構是 Rust 共用核心加各平台原生外殼。
- 先做 macOS，Windows 在 Phase 3。
- AI 後端支援：本機（Ollama、llama.cpp）、Claude、OpenAI 相容端點、Gemini，以及 OS 原生 AI（Apple Foundation Models、Windows AI／Phi Silica）。

---

## 1. 授權矩陣（本專案以 MIT 發佈）

| 來源 | 授權 | 處理方式 |
|---|---|---|
| McBopomofo（openvanilla） | MIT（LICENSE.txt）。`Source/Data` 沒有另外的授權，也沒寫資料出處 | **可用**：參考引擎設計，詞庫可用但要保留 MIT 聲明。上線前到 wiki 或向作者確認資料來源 |
| librime | BSD-3-Clause | **可參考或引用**，要在 NOTICE 標示出處。只用引擎概念，不引入它的 schema 資料（各 schema 授權不同） |
| vChewing | 程式與唯音詞庫是 MulanPSL-2.0（舊版是 MIT-NTL）。詞頻來自 NAER，**限非商業** | **避免**：不複製程式或資料 |
| libchewing／Rust crate `chewing` | LGPL-2.1（二手資訊） | **避免**連結或複製資料 |
| Squirrel、Weasel（Rime 前端） | GPL-3 | **避免**，連看程式碼都不要（避免衍生爭議） |
| PIME（Windows） | LGPL | **避免**，只參考公開的 TSF 文件 |
| Microsoft Windows-classic-samples（TSF 範例） | MIT | **可用**，Windows 階段作為 TSF 骨架參考 |
| 教育部重編國語辭典 | CC BY-ND 3.0 | **避免**（ND 不可改作） |
| libtabe 詞表 | BSD-3 | 可用但要標示出處。**不用**中研院語料詞頻 |
| CNS11643 全字庫 | OGDv1 | 可用，要標示出處 |
| UniFFI（mozilla/uniffi-rs，Rust ↔ Swift 綁定） | MPL-2.0（檔案層級 copyleft） | **可用（使用者決定，2026-12-16）**：只當 FFI 工具使用、不修改其原始檔，HiIme 自己的程式仍以 MIT 發佈；NOTICE 註明原始碼取得處 |
| **嘸蝦米字根表** | 行易公司的專有產品，查不到開源授權 | **不隨附**（見下方說明） |

### 嘸蝦米的處理方式

- 實作通用的 `.cin` 字根表引擎，使用者自行匯入已合法取得的字根表（例如購買嘸蝦米後附的表）。
- repo、測試、文件都不放任何嘸蝦米碼表。測試只用自製的玩具 `.cin`。
- 產品名稱與 UI 不用「嘸蝦米」當品牌，只寫「相容 .cin 字根表輸入法」。
- 同樣的機制也能支援倉頡、行列、大易等，由使用者提供表格。

### 工程守門

- repo 一開始就放 `LICENSE`（MIT）和 `NOTICE`（第三方出處）。
- 加 `cargo-deny`，白名單只放 MIT、Apache-2.0、BSD-2、BSD-3、ISC、Zlib、Unicode。
- 例外：MPL-2.0 為了 UniFFI 加入白名單（使用者決定），只限 UniFFI 這類 FFI 工具；其他 MPL-2.0 依賴要另外討論。
  建置時才用的 `target-lexicon`（Apache-2.0 WITH LLVM-exception，經 uniffi-bindgen 引入、不連結進 App）在 `deny.toml` 以單一套件例外放行。
- 資料檔一律在 `data/SOURCES.md` 記錄出處與授權。

---

## 2. 架構

```
┌──────────── macOS ────────────┐   ┌──────────── Windows（Phase 3）─────┐
│ HiIme.app (Swift, IMKit)      │   │ TSF TIP DLL (Rust windows-rs)    │
│  - 按鍵 → core                │   │  - 載入到每個 App 行程，必須很輕  │
│  - 候選窗／建議浮窗 (AppKit)   │   │  - 經 named pipe 連 daemon       │
│  - Apple FM provider (Swift)  │   │ Windows AI provider (WinRT)      │
└──────────┬────────────────────┘   └──────────┬───────────────────────┘
           │ UniFFI（macOS 同行程）              │ IPC
┌──────────▼──────────────────────────────────▼───────────────────────┐
│ hiime-core (Rust)                                                    │
│  engine/   注音（McBopomofo 風格的詞庫＋Viterbi 組句）、cin 字根表    │
│  context/  上下文快取：TTL、容量上限、加密、per-app 隔離              │
│  ai/       AiProvider trait、排程（debounce、取消、逾時）、建議分段    │
│  config/   TOML 設定、per-IME AI profile、per-app 規則                │
└──────────────────────────────────────────────────────────────────────┘
┌──────────────────────────────────────────────────────────────────────┐
│ 設定介面：macOS 為 HiIme.app 內的原生視窗；Windows 另議（Tauri 候選）  │
└──────────────────────────────────────────────────────────────────────┘
```

### 關鍵設計

- **按鍵路徑不可以被 AI 阻塞。**
  - 組字與選字都同步在 core 完成，目標小於 1 ms。
  - AI 在 tokio runtime 非同步執行，結果用 callback 推回外殼。
- **AiProvider trait**：`complete(ctx) -> Stream<Suggestion>`、`transform(text, task)`、`capabilities()`。
  - Rust 內建：Ollama、OpenAI 相容、Claude、Gemini。
  - **Host provider**：Apple Foundation Models 和 Windows AI 只有 Swift／WinRT API，所以在外殼實作，再透過 UniFFI callback interface 註冊進 core。
  - Apple FM（已實作，provider `apple`）：
    - 只用裝置上的 `SystemLanguageModel.default`，不用 Private Cloud Compute；視為本機 profile。
    - 需要 macOS 26 以上和支援並已開啟 Apple Intelligence 的 Mac。HiIme 仍支援 macOS 13，FoundationModels 以 weak framework 連結，macOS 26 以上才註冊；不支援時設定畫面變灰並顯示原因。
    - Swift 只把 system prompt 和使用者訊息交給模型、回傳原始文字；prompt 組法與回應解析沿用 Rust（`ai/apple.rs`）。
- **API key** 存在 macOS Keychain 或 Windows Credential Manager，不放在 TOML。
- **Windows 用 daemon**：TSF DLL 會被注入到每個 App，裡面不做網路或 AI，一律經 IPC 交給背景 daemon。macOS 的 IME 本身就是獨立行程，MVP 可以先在同一個行程內完成，之後再抽成 daemon。

---

## 3. AI 續寫與 Tab 帶入的互動設計

### 顯示方式

IME 無法在任意 App 裡畫 inline 灰字，所以 MVP 用游標旁的**建議浮窗**（和候選窗同一套 panel，用不同樣式），原因如下：

- 用 marked text 顯示灰字，會讓 App 誤以為正在組字，破壞撤銷與搜尋列行為。
- 有些 App 對 marked text 的支援也很差。

之後可以在選項加入「marked text 灰字模式」，給相容的 App 用。

### 按鍵設計

| 狀態 | 按鍵 | 行為 |
|---|---|---|
| 有建議顯示 | `Tab` | 帶入**下一段**（以詞或標點為單位的 chunk）。連按逐段帶入 |
| 有建議顯示 | `Shift+Tab` | 一次帶入整個建議 |
| 有多個建議 | `Option+1..9`（可自訂） | 切換到第 N 個建議（Tab 帶入） |
| 有多個建議 | `Option+↑／↓` | 切換建議 |
| 有建議顯示 | `Esc` 或繼續打字 | 取消；打字內容和建議開頭相符時，建議保留並往前推。組字中 Esc 交給引擎（注音清掉組字，建議隨之清除）；候選窗開著時 Esc 只關候選窗，建議保留 |
| 沒有建議 | `Tab` | 原樣傳給 App（不吃鍵） |
| 正在組字且有建議 | `Tab`／`Shift+Tab` | 注音組字中（候選窗沒開、沒有未完成符號）：先送出組好的句子，再帶入下一段／全部。候選窗開著或有未完成符號（含字根表的字根）時交給引擎，避免和選字衝突。組字中送給 AI 的上下文包含已組好的漢字 |

### 多段、多個建議的取捨策略（可在設定中選擇，並可依輸入法分別設定）

1. **分段**：模型回傳的建議用斷詞與標點切成 chunk，讓 Tab 逐段吃。
2. **多候選**：同時要 N 個（N 可設定，預設 3），依下列順序排序：
   - 模型信心（有 logprob 就用）；
   - 和個人歷史的相似度；
   - 長度偏好（設定項目可選「短而準」、「平衡」、「長段落」）。
3. **截斷**：信心從某段開始掉到門檻以下時，只顯示到那段，避免長而錯的建議。
4. **去重與一致性**：前綴重疊的候選合併成樹狀，浮窗顯示共同前綴和分歧點。

### 觸發與延遲

- 停止打字約 300 ms（可設定）才送請求；新按鍵會取消正在進行的請求。
- 每個 provider 有逾時預算，逾時就不顯示，不會卡住。
- 用 streaming 先顯示第一段。
- 本機模型負責即時續寫，雲端模型負責品質要求高的任務（翻譯、改寫）。這也是預設的 profile 組合。

---

## 4. 上下文快取與隱私（高風險資料，預設保守）

- **內容**：最近送出的文字，依「App bundle id 加視窗」分桶。保留時間（TTL，預設 30 分鐘）和容量上限都可以設定。
- **儲存**：MVP 只放在記憶體。要跨重開保留時，才用 Keychain 金鑰加密寫入磁碟。
- **一律排除**：
  - 安全輸入、密碼欄位（macOS secure input、Windows password InputScope）；
  - 使用者設定的 App 黑名單（預設包含密碼管理器、終端機的 sudo 情境）。
- **雲端 provider 要明確開啟**，而且可以依輸入法、依 App 開關。設定中可以預覽「這次會送出的內容」。
- 選單列提供「立即清除快取」和「暫停 AI（本次工作階段）」。

---

## 5. 設定介面

- **macOS**：原生設定視窗（SwiftUI），從輸入法選單「偏好設定…」打開，存檔後立即套用到執行中的輸入法。
  Tauri 設定 App 只保留給 Windows／跨平台，之後再討論。
- 下面是設定涵蓋的範圍；目前 macOS 視窗已有字根表、AI profile 與綁定、隱私三部分。

- **輸入法**：啟用哪些（注音、匯入的 .cin），各自的鍵盤配置、選字鍵。
  - 可以匯入多張 `.cin`，每張是一種字根表輸入法，名稱預設取 `%cname`、可以改。設定檔用 `[[cin_tables]]`（id、名稱、檔案）保存，順序就是選單與循環切換的順序。
  - 匯入時把檔案複製到設定檔旁的 `tables/`；存檔時（設定視窗儲存或選單匯入），刪掉 `tables/` 裡沒被引用的 `.cin`。
  - macOS 的輸入模式寫死在 Info.plist，執行中不能新增，系統選單裡的名稱也不能自訂。所以照 OpenVanilla 的做法，系統只有一個「HiIme 字根表」模式；在 HiIme 的輸入法選單列出所有表（打勾目前的）切換，或在字根表模式按 Control+Shift+Space 循環切換。目前使用的表記在 UserDefaults，不寫進設定檔，避免每次切表都重寫設定檔。
- **AI Profiles**：
  - 每個 profile 包含 provider、model、溫度、最大長度、候選數、分段策略、觸發延遲。
  - 每個輸入法和每個 App 各自綁定一個 profile（例如：注音用本機 Qwen，在 Slack 改用 Claude）。
  - 每張字根表可以個別綁定（`[ime]` 的 `cin:<id>`），沒有個別綁定時用 `cin` 的綁定。
- **任務**：續寫、翻譯、改寫、校正，每個任務可以指定不同的 profile 和 prompt 模板（可編輯）。
- **隱私**：TTL、黑名單、雲端開關、快取檢視與清除。
- **快捷鍵**：上面所有按鍵都可以重新綁定。
- 設定檔是 `~/Library/Application Support/HiIme/config.toml`。設定視窗存檔後通知 core 重新載入；core 不監看檔案，手改要重新啟動輸入法。

---

## 6. AI 功能發想（供討論；MVP 只做續寫）

| 功能 | 說明 | 階段 |
|---|---|---|
| 智慧續寫＋Tab | 核心功能 | MVP |
| **AI 重排同音字** | 注音組句時，讓模型依上下文挑同音詞（例如「在／再」、「的／得」），解決注音最大的痛點。也可以在送出前標出可疑字 | P2，高價值 |
| 即時翻譯 | 快捷鍵切換「打中文出英文」或反過來；或選取文字後翻譯取代。浮窗同時顯示原文和譯文 | P2 |
| 語氣改寫 | 正式、口語、精簡、禮貌、條列，選取後套用 | P2 |
| 錯字、標點校正 | 送出前輕量檢查，提示而不自動改 | P2 |
| 字根教練 | 字根表輸入法打字時，如果有更短的碼或簡碼，就提示出來；AI 協助拆字並說明取碼規則（使用者自己的表） | P3 |
| 注音反查與冷僻字 | 用描述找字（「左邊三點水右邊來」） | P3 |
| 個人片語與學習 | 本機學習常用語和專有名詞，加權到詞庫與 AI prompt，完全不上雲 | P2 |
| 回覆草稿 | 讀取剪貼簿或選取的對方訊息，產生回覆候選 | P3 |
| Emoji、符號、格式 | 「:笑」→ emoji；日期、金額、單位格式化 | P3 |
| 語音轉文字整併 | 用 OS 原生聽寫，再由 AI 整理標點 | 之後 |
| 打字統計與回顧 | 本機統計 AI 帶入的比例、省下的按鍵數，讓收穫看得見 | P3 |

---

## 7. MVP 範圍（macOS）

1. **Rust workspace**：`crates/hiime-core`、`crates/hiime-ffi`（UniFFI）、`crates/hiime-cli`（終端機模擬打字，用來測試）。
2. **注音引擎**：
   - 標準大千鍵盤配置；
   - 詞庫格式用自訂文字檔，初版資料來自 McBopomofo（MIT，記錄於 `data/SOURCES.md`）；
   - Viterbi 組句、候選選字。
3. **`.cin` 引擎**：解析 `%keyname`、`%chardef`，支援萬用字元，用玩具表測試。
4. **上下文快取**：只放記憶體，有 TTL 和 per-app 分桶。
5. **AI**：
   - Ollama provider（本機）和 Claude provider（雲端）兩個；
   - 續寫、分段、N 個候選、debounce、取消、逾時。
6. **macOS 外殼**：
   - Swift、InputMethodKit；
   - 候選窗和建議浮窗；
   - Tab、Shift+Tab、Option+數字、Esc；
   - 安全輸入時停用 AI。
7. **設定**：`config.toml`，macOS 用原生設定視窗編輯（見第 5 節）。
8. **授權守門**：`LICENSE`、`NOTICE`、`cargo-deny`、`data/SOURCES.md`。

### 後續階段

- **Phase 2**：OpenAI 相容和 Gemini、Apple FM host provider（已完成）、同音字重排、翻譯與改寫、個人學習。
- **Phase 3**：Windows TSF DLL、設定介面（Tauri 或原生，另議）、daemon、named pipe、Windows AI provider、安裝程式、字根教練等功能。

### 預計檔案結構

```
HiIme/
  LICENSE  NOTICE  README.md  deny.toml  Cargo.toml
  docs/design.md            ← 本文件
  data/SOURCES.md  data/bpmf/…  tests/fixtures/toy.cin
  crates/hiime-core/src/{engine/{bopomofo,cin}, context, ai/{provider,ollama,claude,segment,scheduler}, config}
  crates/hiime-ffi/  crates/hiime-cli/
  macos/HiIme.xcodeproj  macos/HiIme/{AppDelegate,InputController,CandidatePanel,SuggestionPanel}.swift
```

---

## 8. 驗證

- `cargo test`：
  - 注音組字（給定按鍵序列，預期組出的句子）；
  - `.cin` 解析與查碼（玩具表）；
  - 分段與多候選排序（用 mock provider）；
  - 快取 TTL 與排除規則；
  - debounce 與取消（tokio 時間模擬）。
- `cargo deny check licenses` 通過。
- `hiime-cli`：在終端機模擬打字，連本機 Ollama 看建議與 Tab 帶入。
- **macOS 實機測試**：
  1. `xcodebuild` 建置後複製到 `~/Library/Input Methods/`；
  2. `killall HiIme` 後重新選取輸入法（必要時登出再登入）；
  3. 在系統設定 → 鍵盤 → 輸入方式加入；
  4. 在 TextEdit、Safari、Slack 測試組字、選字、Tab、Shift+Tab、Option+數字；
  5. 在密碼欄位和 Terminal 的 sudo 情境確認 AI 停用，快取沒有記錄；
  6. 拔網路或關掉 Ollama，確認打字不受影響。
