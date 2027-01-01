# HiIme

English | [繁體中文](README.zh-Hant.md)

HiIme is a Traditional Chinese input method, macOS first with Windows planned. It supports Bopomofo (Zhuyin) and table-based input methods in the `.cin` format. As you type, it lists words that can follow what you have written, taken from the dictionary, your own past input and AI, in a dropdown like a search box; press Option+number or click to insert one.

> Work in progress (MVP): a Rust core (Bopomofo, `.cin` tables, related words, typo correction) and a macOS input method shell.

- Design document (Chinese): [docs/design.md](docs/design.md)
- Data sources and licenses: [data/SOURCES.md](data/SOURCES.md)
- Example config (AI profiles, privacy): [config.example.toml](config.example.toml)

## Building

```sh
cargo build --workspace
cargo xtask check          # fmt, clippy, tests, cargo deny license check
```

## macOS input method

Requires macOS 13 or later, the Xcode Command Line Tools (`swiftc`, `codesign`) and Rust. No Xcode project is used.

### Build, install and release (xtask)

```sh
cargo xtask build                  # build build/HiIme.app (current architecture only; --debug for a dev build)
cargo xtask install                # build and install to ~/Library/Input Methods, stop the old HiIme process and re-register it (--skip-build skips the build)
cargo xtask uninstall              # remove HiIme from ~/Library and /Library/Input Methods (old pkg installs, with sudo) and the pkg receipts; --purge also deletes the config and the API keys in Keychain, -y skips confirmation
cargo xtask check                  # fmt, clippy, tests, cargo deny license check
cargo xtask publish                # package build/HiIme-<version>-<arch>.pkg (installs to ~/Library/Input Methods); asks whether to also install it on this Mac
cargo xtask clean                  # remove build/ and the Cargo output directory
cargo xtask push -m "message"      # commit all changes and push to GitHub (mrhihi/HiIme); without -m, push only what is committed
cargo xtask version                # current version, suggested next version based on commits, and the release command
cargo xtask release 0.1.1          # also accepts patch / minor / major; --install installs too, -y skips confirmation
```

- `release` runs the checks, bumps the version, builds the pkg, commits, pushes, tags `v<version>` and creates a GitHub Release with the pkg attached.
- Signing: the app is signed with the Apple Development identity found in your keychain, so Keychain "Always Allow" grants survive rebuilds. Set `HIIME_SIGN_IDENTITY` to choose an identity (`-` for ad-hoc). If none is found, the build falls back to ad-hoc signing.
- The pkg is signed only when `HIIME_INSTALLER_IDENTITY` (a Developer ID Installer identity) is set. Gatekeeper blocks an unsigned pkg on double-click; install it with the terminal command below instead.
- The pkg and `install` both install to `~/Library/Input Methods` (current user only) and need no administrator rights. Other users of the same Mac each install their own copy.
- Pkgs up to 0.3.0 installed to `/Library/Input Methods` (all users). Remove that copy before upgrading (`cargo xtask uninstall`, or delete `/Library/Input Methods/HiIme.app` with administrator rights); otherwise the system list shows two copies.
- The version lives in `[workspace.package]` of `Cargo.toml`, in `Cargo.lock` and in `macos/HiIme/Info.plist`; `release` updates all of them.

To install the pkg from the terminal (no sudo):

```sh
installer -pkg HiIme-<version>-<arch>.pkg -target CurrentUserHomeDirectory
```

After the first install:

1. Open System Settings → Keyboard → Input Sources → Edit → ＋, and under Traditional Chinese add "HiIme 注音" (and "HiIme 字根表（.cin）" for tables).
2. `install` asks the system to re-read HiIme's registration, so logging out is usually unnecessary. If HiIme is still missing from the list, the added mode differs from the one you picked, or an update still behaves like the old version, log out and back in. The pkg install has no such step: log out and back in after updating.

### Settings

Open "偏好設定…" (Preferences) from the input method menu (the input method icon in the menu bar). Settings is a separate app ("HiIme 偏好設定", bundled inside HiIme.app): an input method cannot type into its own windows, so a separate app lets you type Chinese with HiIme in the settings fields too.

| Typo correction | AI profiles |
|---|---|
| ![Typo correction and auto-correct rules](docs/images/settings-correction.png) | ![AI profile editor](docs/images/settings-ai.png) |
| **AI bindings** | **Privacy** |
| ![AI bindings per input method and app](docs/images/settings-bindings.png) | ![Privacy settings with app lists](docs/images/settings-privacy.png) |

Sidebar pages:

- **字根表 (Tables)**: the list of `.cin` tables. Import (shows how many entries loaded, or the error), rename, remove, and toggle "整段組字" (compose a whole phrase, send with Enter). Also shows the config file location.
- **錯字修正 (Typo correction)**: mark likely typos, also ask AI, auto-correct learned typos, and your own auto-correct rules (one rule per row, wrong text on the left and correct text on the right; a malformed rule shows the reason below its row).
- **詞語 (Words)**: built-in words (listed company short names from TWSE/TPEx and Taiwanese terms from OpenCC; they only appear as Bopomofo candidates and do not change the default composition until you pick one often, see "Learning" below) and your own word file (`words.txt` next to the config file, one word per line, `#` for comments, an optional reading such as `台泥 ㄊㄞˊ-ㄋㄧˊ`). Import a text file, reveal the file in Finder, or reload after editing it. Mainland terms and words with simplified characters are skipped, with the reasons shown. Your words also take part in Bopomofo composition. Both kinds are known words for typo correction and appear in the related-word list; the word files are used only on this Mac and are never sent to AI.
- **AI Profile**: add or remove AI profiles (Ollama, Claude, Apple's on-device model). "AI 補充數" (AI words) is the most words AI may add to the end of the list (default 3). Each profile has a Test button that sends the sample sentence 「我們明天去」 and shows the short words AI would add after it and the time taken. It warns when that time exceeds the timeout, because such results are dropped while typing.
- **AI 綁定 (AI bindings)**: which profile Bopomofo and the tables use. "字根表（預設）" (tables, default) applies to every table, and each table can override it. Per-app overrides take priority.
- **隱私 (Privacy)**: how long and how much context is kept, apps whose context is never recorded, whether cloud profiles are allowed, and apps that may not use cloud profiles.
- **學習 (Learning)**:
  - "Learn from selected and typed text" (on by default);
  - "Also send learned text to cloud profiles" (off by default);
  - retention in days (default 90) and the maximum number of entries (default 2000);
  - learning statistics: learned entries, and how often local words and AI words were adopted (see "Learning" below);
  - "清除學習紀錄…" (clear learning data): clears immediately after confirmation, without pressing Save.
- **顯示 (Display)**: whether suggestions still appear after Backspace while composing (on by default), and apps in which a cursor mark is drawn inside the composing text.

Each row of an app list shows the app's icon, name and bundle id, and the bundle id can be edited in place. "新增 App" (add app) lets you pick a running app, choose one from /Applications, or type a bundle id. The window remembers its size and position.

Changes take effect as soon as you press Save; there is no need to restart the input method.

- Applying settings, clearing learning data, reading statistics, saving API keys and testing profiles are done by the running input method, over `control.sock` next to the config file, which only your own account can connect to.
  - If the input method has not started yet (you have not switched to HiIme since logging in): Save still writes the config file, which is read on the next start; clearing learning data deletes the data file directly; statistics are not shown; saving an API key or testing a profile asks you to switch to HiIme and type a character first.
- Without a config file, AI is disabled and typing works as usual.
- A Claude API key is entered in the profile's "API key" field and saved to Keychain on Save (service `HiIme <profile name>`, account `hiime`); the config file stores only the service name.
  - The field only shows whether a key is set; it never shows a saved key.
  - If macOS asks whether HiIme may read it, choose "Always Allow". A rebuild changes the signature, so you may need to allow it again.
  - Renaming a profile keeps the saved key under the old service name; entering the key again stores it under the new name.
- The config file is `~/Library/Application Support/HiIme/config.toml`; see [config.example.toml](config.example.toml) for the format.
  - You can still edit it by hand, but restart the input method afterwards (run `cargo xtask install` again, or log out and back in).
  - Saving from Preferences rewrites the whole file, so hand-written comments are lost.
  - If the config file has a syntax error, Preferences only shows the error and cannot save, so the original is never overwritten.
  - You can also put a key in Keychain yourself: `security add-generic-password -s "HiIme Claude" -a hiime -w` (type the key at the prompt rather than on the command line), and set `api_key_keychain = "HiIme Claude"` in the profile.

#### Table mode

Table mode uses `.cin` tables that you import (none are bundled). You can import several; each one is its own input method.

- Import: choose "匯入字根表…" (import table) in the input method menu. A valid table is added to the list and becomes the current one. You can also import from Preferences → 字根表.
  - The file is copied to `~/Library/Application Support/HiIme/tables/`, so moving or deleting the original has no effect.
  - The name defaults to the table's `%cname`, or the file name if there is none; rename it in Preferences → 字根表.
- Switching: macOS has only one "HiIme 字根表（.cin）" input source, so you pick the table in HiIme's input method menu:
  - the menu lists every table with a check mark on the current one; click one to switch;
  - in table mode, Control+Shift+Space switches to the next table in list order;
  - when you switch tables or enter table mode, the first character of the table's name briefly appears next to the cursor (the menu bar icon is always "碼", because macOS does not allow changing it at runtime);
  - the last table you chose is used the next time you enter table mode.
- When the keystrokes match nothing (at the table's maximum code length, or earlier if you press Space; keystrokes containing the wildcard `*` only count at the maximum length), they turn red and the candidate window shows "沒有這個字" (no such character) in red. In apps that ignore input method text colors, such as terminals, look at the candidate window. Keep typing or press Backspace to fix them.
- Characters one key away: when the keystrokes match nothing, Space lists the characters you would get by changing, adding or removing one key, or swapping two adjacent keys; common ones come first, up to 9.
  - This needs typo correction turned on in Preferences → 錯字修正 (off by default), because that is when character frequencies are loaded; with it off you only get the red text. Phrase composition is not required.
  - Press 1–9 to pick (regardless of the table's own selection keys, even if digits are table keys), or Space, which always takes the first one and ignores learned defaults. Esc or Backspace only closes the list and leaves the keystrokes for you to edit. Tab goes to the app as usual and leaves the list open. Any other key closes the list and then works as usual, so you can simply type the missing key.
  - Nothing is listed if there is no such character or the keystrokes contain the wildcard `*`.
  - Codes are never corrected automatically, because several characters are often one key away. Characters picked this way do not count toward learned defaults.
- Phrase composition ("整段組字"): toggled per table in Preferences → 字根表 (off by default). When on, chosen characters stay in the composing area and are sent with Enter, as in Bopomofo:
  - ← → move the cursor and you insert at the cursor; ↓ re-picks the character before the cursor (highlighted while re-picking); Enter or Space picks the first candidate while re-picking;
  - while the composing area has text, characters the table does not have (punctuation, letters, digits) go into it as they are, and so does Space when no keystrokes are pending;
  - Backspace deletes keystrokes first, then characters; Esc clears keystrokes first, then the whole area;
  - switching windows sends the composed characters (not pending keystrokes).
- Removing: remove the table in Preferences → 字根表 and save. Whenever settings are saved (from Preferences or a menu import), `.cin` files in `tables/` that no table uses are deleted.
- The single `cin_table` key of older config files still works (named after `%cname`) and is rewritten as `[[cin_tables]]` when settings are saved.

If there is no table or it fails to load, keys pass through to the app, so typing never gets stuck. After switching to this mode, or switching apps or focus while in it, the first key shows the reason next to the cursor; it disappears after a few seconds or at the next key.

### Usage

| Key | Action |
|---|---|
| Bopomofo keys, tones, Space | Compose; once composed, Space or ↓ opens the candidates |
| 1–9 | Pick a candidate; with more than 9, page with ← → or PageUp/PageDown |
| Enter | Send the composed sentence (in a table without phrase composition, send the typed keystrokes); if a typo fix is selected with Tab, apply that fix instead |
| Tab / Shift+Tab | With typo marks, cycle forward/backward through all fixes; otherwise passed to the input method or the app as usual |
| Option+1–7, or click | Insert the Nth word in the related-word list; while composing (even with candidates open or a syllable or keystrokes half typed), first send the composed sentence, then the chosen word, and drop the half-typed part |
| Control+Shift+Space | In table mode, switch to the next table (with two or more tables; half-typed keystrokes are cleared) |
| Esc | In order, one step per press: clear typo marks (auto-corrections are reverted at the same time), close the related-word list, then pass to the input method (Bopomofo clears the composition). With candidates open, close them first; with a syllable or keystrokes half typed, the input method clears those first |

The top line of the input method menu shows the AI status: the active profile and model, the latest result (time taken and number of words added, a timeout or an error), or why AI is not used (for example, no profile is bound to this input method). Below it are "清除上下文快取" (clear context cache), "清除學習紀錄…" (clear learning data), "暫停 AI（本次工作階段）" (pause AI for this session), the table list (checked is current; click to switch), "匯入字根表…" (import table) and "偏好設定…" (Preferences).

#### Mistyped Bopomofo

When you finish a syllable (with a tone key or Space) and the dictionary has no such reading:

- If the spelling is invalid, there is only one reasonable correction (regardless of tone), and the corrected spelling exists in the tone you typed, it is corrected right away and the tone is kept, for example ㄐㄩㄜˊ→ㄐㄩㄝˊ, ㄈㄨㄥ→ㄈㄥ, ㄐㄠˋ→ㄐㄧㄠˋ.
- If there are several corrections (ㄅㄨㄥ could be ㄅㄥ or ㄅㄧㄥ), none at all, the corrected spelling does not exist in that tone (such as ㄐㄩㄜ˙), or only the tone is wrong (such as ㄅㄧㄥˊ), HiIme does not guess. The syllable stays in place in red and the candidate window shows "ㄅㄨㄥ　沒有這個字" (no such character) in red. In apps that ignore input method text colors, such as terminals, look at the candidate window.

While a syllable is red:

- type the Bopomofo of the next character: the red syllable disappears and does not mix with the new one;
- press a tone key or Space: try again with that tone;
- press Backspace: delete the tone first (the first tone has no mark, so the last symbol is deleted), then keep editing;
- press Enter or switch windows: only the composed sentence is sent and the red syllable is dropped; Esc clears the whole sentence.

#### Related words

As you type, the bottom of the candidate window lists up to 7 short words that can come next. For example, typing 「會議」 lists 「會議**室**」 and 「會議**記錄**」, with the part to be added in bold. Press the Option+number shown on the right, or click the row, to insert it; the next batch then appears.

- Sources, in order: words you picked or typed before in a similar context (see "Learning" below), then the dictionary (including the built-in words and your own), at most 5 from the two together. AI words arrive a little later and are added at the end with a small gray "AI" tag, so the numbers already shown never change. AI words with simplified characters, or that are Mainland terms, are left out.
- The list is rebuilt whenever the text changes. It closes when you send with Enter, press Esc, or the text ends with punctuation. It also closes when nothing is left to send after you press Backspace, and comes back once you type again. While something is still being composed, the list stays by default; you can turn that off in Settings → 顯示 (Display). While composing, the first Esc only closes the list; the next one clears the composition.
- After function words such as 的, 了 or 是, the dictionary usually has nothing useful to add, so only learned words and AI words appear.
- It works without AI; you just do not get the AI words. Nothing is shown in password fields, in apps whose context is not recorded, or while AI is paused.

#### Typo correction

Turn it on in Preferences → 錯字修正 (off by default). Characters in the composing area that are likely typos get a thin red underline, and the first line of the candidate window lists every fix, for example "修正：到→道／知→直｜再→在" ("／" separates two ways to fix the same error; "｜" separates different errors):

- Candidates are homophones and near-homophones (different tone, ㄓㄔㄕ↔ㄗㄘㄙ, ㄣ↔ㄥ); tables also look for characters with the same code or a code one key away. Homophones come from the Bopomofo dictionary; tables need phrase composition turned on.
- ㄣ/ㄥ mix-ups: for example 「因該→應該」, with the same tone. ㄨㄣ/ㄨㄥ and ㄩㄣ/ㄩㄥ (准/種, 運/用) sound quite different and are not looked up.
- One key away (tables only): a missing, extra or wrong key, or two adjacent keys swapped, for example 「裀道→知道」 or 「圖以→可以」. These are marked only when the typed character forms no word with its neighbors and the change reads clearly better, so not every slip is caught. Names and terms missing from the dictionary may be marked by mistake; add them to your word list to stop that.
- Text you have sent counts as known words and is no longer marked, except when the dictionary alone makes it clear that it is a typo (for example 「因該」 that was sent uncorrected). If a word you really use keeps being marked for this reason, add it to your word list.
- At first no fix is selected and Enter sends the sentence as usual. Tab selects the first fix and cycles to the next (Shift+Tab goes back); Enter applies the selected fix (removing the other way to fix the same error and keeping the rest). Esc clears all marks, and an unchanged sentence is not marked again.
- When word frequency alone cannot tell which character to fix (for example 「你知到」 needs 到→道 but 「知到世界的盡頭」 needs 知→直), both ways are listed for you to choose.
- Only the composing area is corrected; text already sent is left alone.
- Typos you correct often (it gets better as you type): with learning on, HiIme remembers the word you corrected, for example 「再家→在家」:
  - Sources: applying a fix (Tab, Enter), re-picking a character (↓, or Space in Bopomofo, then another candidate), and deleting the last character and typing a different one in the same place (only changes of exactly one character count). Learning happens when the sentence is sent; text you clear is not learned. Correction must be on.
  - How much is remembered: the sentence is split into words and only the corrected word is kept. If that word is a single character, or the wrong version is also a word (「哪邊」 and 「那邊」), one word on each side is kept too, for example 「下次在說→下次再說」.
  - The AI does the splitting (with "也用 AI 判斷" on and an AI profile bound, the sent sentence goes to it in the background). If it is unavailable or its answer does not match the sentence, the dictionary is used instead.
  - Each word is counted separately and takes effect after at least 2 accepts and more accepts than rejects; from then on its fix shows a small gray "常錯" (frequent typo) tag. Pressing Esc on a marked fix, or choosing the other way to fix the same error, counts as a reject.
  - Where a remembered word appears, the threshold is relaxed. For example, after fixing 「再家→在家」, 「我再家裡」 also gets 再→在 marked. Elsewhere the normal rule applies, so fluent sentences such as 「再見了朋友」 or 「我再說一次」 are not marked. A match that cuts through another word does not count either: 「以經→已經」 leaves 「所以經常」 alone, unless the result reads clearly better, as with 「我以經常常去」.
  - Tables: a character you often change to is offered even if it is not a homophone, same-code or one-key-away character, as long as the table has a code for it; applying it uses its shortest code. Bopomofo only strengthens existing homophone and near-homophone candidates.
  - With AI correction on, the learned words relevant to the sentence are also sent to the AI as examples (for cloud profiles, only with "Also send learned text to cloud profiles").
  - Stored encrypted with the learning data, and cleared together with it.
- Auto-correct (without pressing Tab):
  - Your own rules: in Preferences → 錯字修正, press "新增規則" (add rule) and fill in the wrong text on the left and the correct text on the right, with the same number of characters, for example 「我再家→我在家」. When the left side appears in the composing area, it is replaced by the right side. Longer rules are less likely to fire by mistake; 「再→在」 changes every 再. Bopomofo can only change to homophones and near-homophones; tables can change to any character the table has a code for.
  - Learned typos: with "學到的常錯字直接改" (auto-correct learned typos) on, a remembered word is also corrected automatically once it has been accepted 3 or more times and never rejected. Words learned at the end of a sentence, with nothing after them, are only marked, because an unfinished sentence would match too. On by default; it only applies while typo correction is on. Corrections accepted 2 or more times are listed in the same rule table, tagged "學到的" (learned), with how often they were accepted and whether they are applied directly or only marked. The pencil button lets you edit the word in place (its counts are kept, and the change applies when you press Save); removing one takes effect immediately.
  - Auto-corrected characters get a dotted underline, and the first line of the candidate window shows "已改：再→在　Esc 復原" (changed: 再→在, Esc to undo). The first Esc reverts every auto-correction (a learned pair records a reject and is no longer auto-corrected), and reverted characters are not changed again; Enter sends as usual.
- Detection runs locally with the dictionary and the learning data. With "也用 AI 判斷" (also ask AI) on and an AI profile bound to the input method, the AI also proofreads the whole sentence in the composing area (without earlier text). Only changes that match a homophone, near-homophone, same-code or one-key-away candidate are used, and the result is dropped entirely if it changes too much or alters the length. Typos outside the candidates are not caught, for example 「己經」 in Bopomofo (己 and 已 sound too different; tables mark it only when the two share a code or are one key apart, and 己 is the default candidate for its code); with tables, you can add your own auto-correct rule for them. The privacy rules are the same as for related words (nothing is sent from blocked apps, password fields, or where cloud is not allowed).

#### Learning

Candidates you pick often become the default. Once you have picked a character or word at least 3 times for the same code or reading, and more often than the original default, it takes over; use the original more again and it switches back. The order of the candidate list and the number keys never change.

- Tables: the learned default is highlighted in the candidate window and Space picks it. If it is on another page, the end of the line shows "Space" followed by the character. Codes with the wildcard `*` are not learned, and re-picking with ↓ still picks the first candidate.
- Bopomofo: the learned character or word is composed directly. A learned single character does not change words that contain it (learning 她 leaves 他們 as it is).
- Only text you actually send counts. Each table is counted separately. These counts are never sent to AI, and they follow the learning switch, the retention period and "清除學習紀錄" like the rest.

HiIme also records the words you pick from the related-word list and what you type next, so the related words get closer to how you write:

- What is recorded:
  - a word inserted from the list (Option+number or click), even a single character; words you do not pick are not recorded;
  - what you type yourself after the list appears, at least 2 characters (up to sentence-ending punctuation, a non-text key such as Enter, or 30 characters). If you edit with Backspace after sending, what was collected is dropped and collection restarts from there (Backspace while composing does not count).
- What it is used for:
  - the top of the related-word list, at most 3 words: when the preceding text matches a past one (at least 4 characters, or all of it if it was shorter) and you have picked the word, or typed it at least twice;
  - examples sent to the AI, so it follows your wording;
  - typo correction, to know the words you use and the typos you often fix.
- Statistics (the 學習 page in Preferences):
  - the number of learned entries, and how many times text was recorded as selected or typed;
  - how often local words and AI words appeared and were adopted, and the adoption rate. Both are counted in rounds, from when the list appears until you finish a sentence (sentence-ending punctuation, Enter, 30 characters and so on). Only choosing a word with Option+number or a click counts as adopted, once per round, credited to the source of the last word chosen.
  - Counted since learning data was last cleared, stored encrypted with it, and reset when it is cleared; counted only with learning on, outside password fields and blocked apps.
- Privacy:
  - Stored in `~/Library/Application Support/HiIme/learning.bin`, encrypted with a key kept in Keychain (service `HiIme Learning Key`). Choose "Always Allow" when macOS asks; if you deny it, learning data stays in memory only and is lost when the input method restarts.
  - Changes are written to the file about 30 seconds later; quitting the input method within that time loses the latest records.
  - Nothing is recorded or used in password fields or blocked apps.
  - All input modes and apps share one store: what is learned in one app shows up in the list in others.
  - By default it is used as examples only for local profiles. With "Also send learned text to cloud profiles" on, cloud profiles receive it too, except what was learned in apps on the "may not use cloud" list (the related-word list and examples for local profiles still use it). Records from older versions do not know their source and are never sent to the cloud.
  - Turning learning off keeps the data and only stops recording and using it; use "清除學習紀錄" to delete it.

Apple's on-device model (provider `apple`) uses the macOS Foundation Models on-device model: no network, no API key, and not subject to "allow cloud". It needs macOS 26 or later and a Mac that supports Apple Intelligence with it turned on. Otherwise the option is grayed out in Preferences with the reason, and a configured profile simply adds no words; typing works as usual.

Ollama requests send `think: false`: models that think first (such as gemma4 or qwen3) would otherwise spend all of max tokens thinking and return nothing. After an idle model is unloaded, the first request reloads it and may exceed the timeout; raise the timeout if you often use a large model.

### Manual test checklist

1. Run `cargo xtask install` and add HiIme in System Settings.
2. Switch to HiIme 注音; if nothing happens, run `killall HiIme` and select the input method again, logging out and back in if needed.
3. Check that "HiIme 注音" and "HiIme 字根表（.cin）" both appear in the input source list and the menu bar icons look right.
4. In TextEdit, Safari and Slack, test:
   - composing (for example `su3cl3` plus Enter gives 「你好」) and picking candidates (with paging);
   - typing 「會議」 shows the related-word list, and with an AI profile set up, a short pause adds words tagged "AI" at the end; test Option+number and Esc, that rows highlight under the mouse, that one click inserts the word without the app losing focus, and that the list moves above the cursor near the bottom of the screen;
   - switching windows or clicking elsewhere sends or clears the composition correctly;
   - with phrase composition on for a table, chosen characters stay in the composing area, ← → and re-picking work, and Enter sends;
   - with typo correction on, homophone and near-homophone typos (and same-code and one-key typos in tables) are marked; Tab cycles, Enter applies, Esc clears the marks.
5. Type in a password field and at a `sudo` prompt in Terminal; check that no related-word list appears and nothing remains after "清除上下文快取" (clear context cache).
6. Unplug the network or stop Ollama; check that typing is unaffected and does not stall.

## License

HiIme is released under the [MIT License](LICENSE). See [NOTICE](NOTICE) for third-party attributions.

This repository does not bundle any proprietary input tables (such as Boshiamy); import `.cin` files you have obtained legally.
