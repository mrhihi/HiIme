# HiIme

HiIme 是一個跨平台（先 macOS，之後 Windows）的中文輸入法，支援注音與相容 `.cin` 字根表的輸入法，並以 AI 依最近輸入的上下文推論後續內容，按 Tab 帶入。

> 開發中（MVP）：Rust 核心（注音、.cin 字根表、AI 續寫）與 macOS 輸入法外殼。

- 設計文件：[docs/design.md](docs/design.md)
- 資料來源與授權：[data/SOURCES.md](data/SOURCES.md)
- 設定檔範例（AI profile、隱私）：[config.example.toml](config.example.toml)

## 建置

```sh
cargo build --workspace
cargo xtask check          # fmt、clippy、test、cargo deny 授權檢查
```

## macOS 輸入法

需要 macOS 13 以上、Xcode Command Line Tools（`swiftc`、`codesign`）與 Rust。不使用 Xcode 專案。

### 建置、安裝與發佈（xtask）

```sh
cargo xtask build                  # 產出 build/HiIme.app（只含目前機器的架構；--debug 為開發版）
cargo xtask install                # 建置並安裝到 ~/Library/Input Methods，結束舊的 HiIme 行程並請系統重新讀取登錄資料（--skip-build 不重建）
cargo xtask uninstall              # 移除 ~/Library 與 /Library/Input Methods 的 HiIme（後者用 sudo）及 pkg 收據；--purge 一併刪設定檔與 Keychain 的 API key，-y 略過確認
cargo xtask check                  # fmt、clippy、test、cargo deny 授權檢查
cargo xtask publish                # 打包 build/HiIme-<版本>-<架構>.pkg（安裝到 /Library/Input Methods），詢問是否也裝到 ~/Library
cargo xtask clean                  # 清除 build/ 與 Cargo 輸出目錄
cargo xtask push -m "訊息"         # commit 所有變更並推送到 GitHub（mrhihi/HiIme）；不帶 -m 只推送已 commit 的內容
cargo xtask version                # 目前版本、依 commit 建議的下個版本與 release 指令
cargo xtask release 0.1.1          # 也接受 patch / minor / major；--install 同時安裝，-y 略過確認
```

- 簽章：自動使用鑰匙圈裡的 Apple Development 身分，重建後 Keychain 的「永遠允許」不會失效；`HIIME_SIGN_IDENTITY` 可指定身分（`-` 為 ad-hoc），找不到時退回 ad-hoc。
- pkg 設定 `HIIME_INSTALLER_IDENTITY`（Developer ID Installer）才會簽章，否則 Gatekeeper 會警告。
- pkg 裝在 `/Library/Input Methods`（所有使用者），`install` 裝在 `~/Library/Input Methods`（只有自己）；兩處都有時系統清單會出現兩份，留一份即可。
- 版本號存在 `Cargo.toml` 的 `[workspace.package]`、`Cargo.lock` 與 `macos/HiIme/Info.plist`，由 `release` 一起更新。

第一次安裝後：

1. 打開「系統設定 → 鍵盤 → 輸入方式 → 編輯 → ＋」，在「繁體中文」下加入「HiIme 注音」（及「HiIme 字根表（.cin）」）。
2. `install` 會請系統重新讀取 HiIme 的登錄資料，通常不必登出；清單裡仍沒有 HiIme、加入的模式和選的不一樣，或更新後仍是舊版行為時，登出再登入。pkg 安裝版沒有這一步，更新後請登出再登入。

### 設定

從輸入法選單（選單列的輸入法圖示）打開「偏好設定…」：

- **一般**：字根表清單，可匯入（顯示可載入的字根數或錯誤）、改名、移除；設定檔位置。
- **AI**：新增或刪除 AI profile（Ollama／Claude／Apple 內建模型），設定注音、字根表各用哪個 profile（「字根表（預設）」套用到所有字根表，也可以每張表個別設定），以及依 App 覆寫。每個 profile 有「測試」按鈕：送出固定的範例句子，顯示模型給的建議與耗時；耗時超過逾時設定時會提醒（打字時那樣的結果會被丟棄）。
- **隱私**：上下文保留時間與容量、App 黑名單、是否允許雲端、不可用雲端的 App，以及學習設定：
  - 「從選取與自行輸入的內容學習」（預設開啟）；
  - 「學習紀錄也送給雲端 profile」（預設關閉）；
  - 保留天數（預設 90）與筆數上限（預設 2000）；
  - 「清除學習紀錄（目前 N 筆）」：確認後立即清除，不必按儲存；
  - 「學習統計」：學到的紀錄、本機候選與 AI 建議的採用率（見下方「學習」）。

按「儲存」後立即生效，不必重新啟動輸入法。

- 沒有設定檔時 AI 停用，打字照常。
- Claude 的 API key 在 profile 的「API key」欄輸入，儲存時寫進 Keychain（服務名稱 `HiIme <profile 名稱>`，帳號 `hiime`），設定檔只記服務名稱。
  - 欄位只顯示「已設定／未設定」，不會顯示已存的 key。
  - HiIme 讀取時系統若詢問是否允許，選「永遠允許」。重新建置後簽章改變，可能需要再允許一次。
  - profile 改名時，已存的 key 仍用原本的服務名稱；重新輸入 key 才會改存到新名稱。
- 設定檔是 `~/Library/Application Support/HiIme/config.toml`，格式見 [config.example.toml](config.example.toml)。
  - 仍可手改，但手改後要重新啟動輸入法（再跑一次 `cargo xtask install`，或登出再登入）才會生效。
  - 從設定視窗儲存會重寫整個檔案，手寫的註解不會保留。
  - 設定檔格式錯誤時，設定視窗只顯示錯誤、不能儲存，避免覆寫原檔。
  - 手動把 key 放進 Keychain 也可以：`security add-generic-password -s "HiIme Claude" -a hiime -w`（依提示輸入，不要把 key 寫在指令列），profile 寫 `api_key_keychain = "HiIme Claude"`。

#### 字根表模式

字根表模式使用匯入的 `.cin` 字根表（repo 不隨附），可以匯入多張，每張是一種輸入法。

- 匯入：輸入法選單「匯入字根表…」選檔，驗證通過後加進清單並切換到這張表；也可以在「偏好設定… → 一般」匯入。
  - 檔案會複製到 `~/Library/Application Support/HiIme/tables/`，之後原檔移動或刪除都不影響。
  - 名稱預設取 `.cin` 的 `%cname`，沒有就用檔名；可在「偏好設定… → 一般」改名。
- 切換：系統輸入方式只有一個「HiIme 字根表（.cin）」，要用哪張表在 HiIme 的輸入法選單切換：
  - 選單列出所有字根表，目前使用的打勾，點選就切換；
  - 字根表模式下按 Control+Shift+Space，依清單順序換到下一張；
  - 切換表或切到字根表模式時，游標旁會短暫顯示表名稱的第一個字（選單列圖示固定是「碼」，系統不提供執行中更換）；
  - 記住上次選的表，下次切到字根表模式時沿用。
- 移除：在「偏好設定… → 一般」移除後儲存。存檔時（偏好設定儲存或選單匯入），`tables/` 裡沒有任何一張表使用的 `.cin` 會一併刪除。
- 舊設定檔的單一 `cin_table` 仍可使用（名稱取 `%cname`），存檔時（偏好設定儲存或選單匯入）會改寫成 `[[cin_tables]]` 格式。

沒有字根表或載入失敗時，按鍵照樣交給 App（不會卡住打字），切到這個模式，或在這個模式下切換 App／輸入焦點後，第一個按鍵會在游標旁顯示原因，幾秒後或下次按鍵時消失。

### 使用

| 按鍵 | 行為 |
|---|---|
| 注音鍵、聲調、Space | 組字；組字完成後 Space 或 ↓ 叫出候選 |
| 1–9 | 選候選；候選超過 9 個時用 ← → 或 PageUp／PageDown 翻頁 |
| Enter | 送出組好的句子 |
| Tab | 有 AI 建議時帶入下一段；注音組字中會先送出組好的句子再帶入（候選窗開著或音節打到一半時照常交給輸入法；沒有建議時照常送給 App） |
| Shift+Tab | 帶入整個建議 |
| Option+1–9、Option+↑／↓ | 切換選中的建議（之後按 Tab 帶入） |
| Control+Shift+Space | 字根表模式下切換到下一張字根表（有兩張以上時；打到一半的字根會清除） |
| Esc | 取消建議；組字中交給輸入法（注音清掉組字，建議隨之清除；候選窗開著時只關候選窗，建議保留） |

輸入法選單最上面一行顯示 AI 狀態：使用中的 profile 與模型、最近一次結果（耗時與建議數、逾時或錯誤訊息），或沒有使用 AI 的原因（例如這個輸入法沒有綁定 profile）。其下提供「清除上下文快取」、「清除學習紀錄…」、「暫停 AI（本次工作階段）」、字根表清單（打勾的是目前使用的表，點選切換）、「匯入字根表…」與「偏好設定…」。

#### 學習

出現建議後，HiIme 會記下你接下去的內容，讓之後的建議更貼近你的寫法：

- 記錄的內容：
  - 用 Tab／Shift+Tab 帶入的建議，或打的字和建議吻合；
  - 沒選建議、自己打的內容（收到句末標點、Enter 等非文字鍵或 30 字為止）；
  - 沒被採用的建議，之後排序時往後放。
  - 送出後又用 Backspace 修改就不記錄（組字中的 Backspace 不影響）；沒出現建議時也不記錄。
- 用途：
  - 建議排序：像你選過或打過的內容排前面；
  - 送給 AI 當範例，參考你的用詞與風格；
  - 本機候選：打到和以前相同的開頭時，不等 AI 立即顯示（沒有設定 AI 也會出現；但沒有 AI 時不會出現 AI 建議，所以不會累積新紀錄，只用以前學到的）。浮窗裡本機候選的行尾有灰色小字「記憶」；AI 給出同一句時也算本機候選。
- 統計（偏好設定的隱私頁）：
  - 學習紀錄筆數，以及記下選取、自行輸入、略過各幾次；
  - 本機候選、AI 建議各出現幾次、採用幾次與採用率。「出現」以建議回合計（一次出現建議到接下去的內容告一段落）；回合中在分歧前已有至少 2 字和某個建議吻合（Tab 帶入或打字吻合）就算「採用」，計入最後吻合的那個建議的來源；只按 Esc 不算採用。
  - 從上次清除學習紀錄起累計，和學習紀錄一起加密存檔，清除時歸零；只在學習開啟、不是密碼欄位或黑名單 App 時累計。
- 隱私：
  - 存在 `~/Library/Application Support/HiIme/learning.bin`，用存在 Keychain 的金鑰（服務名稱 `HiIme Learning Key`）加密。系統詢問是否允許存取時選「永遠允許」；拒絕時學習紀錄只放記憶體，重新啟動輸入法就沒了。
  - 有異動後約 30 秒才寫入檔案，這段時間內結束輸入法，最後的紀錄會遺失。
  - 密碼欄位與 App 黑名單中不記錄也不使用。
  - 所有輸入模式與 App 共用一份：在一個 App 學到的內容，也會出現在其他 App 的建議裡。
  - 預設只給本機 profile 當範例。開啟「學習紀錄也送給雲端 profile」後，雲端 profile 也會收到，但在「不可用雲端」名單的 App 中學到的內容不會當雲端範例（本機 profile 的範例、排序與本機候選仍會使用）。舊版學習紀錄沒有記下來源，升級後一律不送雲端。
  - 關閉學習時不刪資料，只停止記錄與使用；要刪除請用「清除學習紀錄」。

Apple 內建模型（provider `apple`）用的是 macOS 的 Foundation Models 裝置上模型，不連網路、不需要 API key，也不受「允許雲端」限制。需要 macOS 26 以上，以及支援並已開啟 Apple Intelligence 的 Mac；不符合時設定視窗的選項變灰並顯示原因，已設定的 profile 只是沒有建議，打字照常。

Ollama 請求會帶 `think: false`：會先思考的模型（例如 gemma4、qwen3）不關掉的話，思考就用完 max tokens，回應是空的。模型閒置被卸載後，第一次請求要重新載入，可能超過逾時；常用大模型時可把逾時調高。

### 實機測試清單

1. 執行 `cargo xtask install`，在系統設定加入 HiIme。
2. 切換到 HiIme 注音；沒反應時執行 `killall HiIme` 後重新選取輸入法，必要時登出再登入。
3. 確認「HiIme 注音」與「HiIme 字根表（.cin）」都出現在輸入方式清單，選單列圖示正常。
4. 在 TextEdit、Safari、Slack 測試：
   - 組字（例如 `su3cl3` 加 Enter 得到「你好」）與選字（翻頁）；
   - 設好 AI profile 後，打字停頓會出現建議浮窗，測試 Tab、Shift+Tab、Option+數字、Esc；
   - 切換視窗或點到別處時，組字有正確送出或清除。
5. 在密碼欄位與 Terminal 的 `sudo` 提示下打字，確認沒有建議浮窗，「清除上下文快取」後也沒有殘留。
6. 拔網路或關掉 Ollama，確認打字不受影響、沒有卡頓。

## 授權

本專案以 [MIT License](LICENSE) 發佈。第三方出處見 [NOTICE](NOTICE)。

本 repo 不隨附任何專有字根表（例如嘸蝦米）；請自行匯入已合法取得的 `.cin` 檔。
