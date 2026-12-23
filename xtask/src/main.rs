//! HiIme 專案工作：`cargo xtask <command>`。
//!
//! 版本號存在根目錄 Cargo.toml 的 `[workspace.package]`、Cargo.lock 的 workspace 成員，以及
//! macos/HiIme/Info.plist 的 CFBundleShortVersionString／CFBundleVersion；release 會一起改。

use std::collections::BTreeSet;
use std::env;
use std::fmt;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

type Result<T = ()> = std::result::Result<T, String>;

const REPO_URL: &str = "https://github.com/mrhihi/HiIme.git";
const REPO_SLUG: &str = "mrhihi/HiIme";
const BRANCH: &str = "main";
const APP_NAME: &str = "HiIme";
/// 設定 App 的執行檔與 bundle 名稱（在 HiIme.app/Contents/Applications/ 裡）。
const SETTINGS_NAME: &str = "HiImeSettings";
/// 與 Info.plist 的 LSMinimumSystemVersion 一致；Rust 與 Swift 的目標版本要相同才能連結。
const DEPLOYMENT_TARGET: &str = "13.0";
const INFO_PLIST: &str = "macos/HiIme/Info.plist";
const VERSION_FILES: [&str; 3] = ["Cargo.toml", "Cargo.lock", INFO_PLIST];
/// Cargo.lock 中使用 workspace 版本號的套件。
const LOCK_PACKAGES: [&str; 4] = ["hiime-core", "hiime-ffi", "hiime-cli", "uniffi-bindgen"];

const USAGE: &str = "\
用法：cargo xtask <command> [options]

  build    [--debug]                          建置 build/HiIme.app
  install  [--skip-build]                     建置並安裝到 ~/Library/Input Methods，結束舊的 HiIme 行程
  uninstall [--purge] [-y | --yes]            移除 ~/Library 與 /Library/Input Methods 的 HiIme 及 pkg 收據
                                              （/Library 的是舊版 pkg 裝的，用 sudo）；--purge 一併刪除設定檔與 Keychain 的 API key
  check                                       fmt、clippy、test、cargo-deny 授權檢查
  publish  [--skip-build]                     打包成 pkg 安裝檔（安裝到 ~/Library/Input Methods，不需管理員權限）
           [--install | --no-install]         是否同時安裝到這台 Mac（未指定則詢問）
  clean                                       清除 build/ 與 Cargo 輸出目錄
  push     [-m <訊息>]                        推送到 GitHub；帶 -m 會先 commit 所有變更
  version                                     顯示目前與建議的下個版本
  fetch-words                                 （開發用，會連網）重新產生 data/words/ 的內建詞語檔
  release  <X.Y.Z|patch|minor|major>          檢查 → 升版 → pkg → commit → push → tag → GitHub Release
           [--install] [-y | --yes]

build 會自動用鑰匙圈裡的 Apple Development 簽章（重建後 Keychain 授權不會失效）；
可用 HIIME_SIGN_IDENTITY 指定身分（`-` 為 ad-hoc），找不到時退回 ad-hoc。
pkg 要簽章時設定 HIIME_INSTALLER_IDENTITY（Developer ID Installer），否則不簽。
Cargo 輸出目錄預設為專案的 target/，可用 CARGO_TARGET_DIR 覆寫。";

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match dispatch(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("\n✗ {err}");
            ExitCode::FAILURE
        }
    }
}

fn dispatch(args: &[String]) -> Result {
    let (cmd, rest) = match args.split_first() {
        Some((cmd, rest)) => (cmd.as_str(), rest),
        None => {
            println!("{USAGE}");
            return Ok(());
        }
    };
    let mut opts = Opts::parse(rest);
    // 先取出所有參數並拒絕多餘的，再開始執行，避免跑完才發現打錯。
    match cmd {
        "build" => {
            let debug = opts.flag("--debug");
            opts.finish()?;
            build(debug).map(|_| ())
        }
        "install" => {
            let skip_build = opts.flag("--skip-build");
            opts.finish()?;
            let app = if skip_build {
                existing_app()?
            } else {
                build(false)?
            };
            install_app(&app)
        }
        "uninstall" => {
            let purge = opts.flag("--purge");
            let yes = opts.flag("-y") || opts.flag("--yes");
            opts.finish()?;
            uninstall(purge, yes)
        }
        "check" => {
            opts.finish()?;
            check()
        }
        "publish" => {
            let skip_build = opts.flag("--skip-build");
            let install = match (opts.flag("--install"), opts.flag("--no-install")) {
                (true, true) => return Err("--install 與 --no-install 只能擇一".into()),
                (true, false) => Some(true),
                (false, true) => Some(false),
                (false, false) => None,
            };
            opts.finish()?;
            publish(skip_build, install).map(|_| ())
        }
        "clean" => {
            opts.finish()?;
            clean()
        }
        "push" => {
            let message = opts.value("-m")?;
            opts.finish()?;
            push(message)
        }
        "version" => {
            opts.finish()?;
            version()
        }
        "fetch-words" => {
            opts.finish()?;
            fetch_words()
        }
        "release" => {
            let install = opts.flag("--install");
            let yes = opts.flag("-y") || opts.flag("--yes");
            let spec = opts
                .positional()
                .ok_or("請指定版本：cargo xtask release <X.Y.Z|patch|minor|major>")?;
            opts.finish()?;
            release(&spec, install, yes)
        }
        "help" | "-h" | "--help" => {
            println!("{USAGE}");
            Ok(())
        }
        other => Err(format!("未知的指令 `{other}`\n\n{USAGE}")),
    }
}

// ---------------------------------------------------------------- build

/// Rust 核心（staticlib）→ UniFFI Swift 綁定 → swiftc 編譯連結 → 組成 build/HiIme.app → 簽章。
/// 只建置目前機器的架構，不需要 Xcode 專案。
fn build(debug: bool) -> Result<PathBuf> {
    let root = root();
    let gen_dir = build_dir().join("gen");
    let app = app_path();
    let src = root.join("macos/HiIme");

    println!("==> 建置 Rust 核心（hiime-ffi staticlib）");
    let mut cargo = cargo_cmd();
    cargo.args(["build", "-p", "hiime-ffi"]);
    if !debug {
        cargo.arg("--release");
    }
    run(&mut cargo)?;
    let lib = target_dir().join(profile(debug)).join("libhiime_ffi.a");

    println!("==> 產生 UniFFI Swift 綁定");
    remove_if_exists(&gen_dir)?;
    remove_if_exists(&app)?;
    create_dir(&gen_dir)?;
    run(cargo_cmd()
        .args(["run", "--quiet", "-p", "uniffi-bindgen", "--"])
        .args(["--swift-sources", "--headers", "--modulemap"])
        .args([
            "--module-name",
            "hiime_ffiFFI",
            "--modulemap-filename",
            "module.modulemap",
        ])
        .arg(&lib)
        .arg(&gen_dir))?;

    println!("==> 編譯 Swift 並連結");
    let contents = app.join("Contents");
    create_dir(&contents.join("MacOS"))?;
    create_dir(&contents.join("Resources"))?;
    let shared = files_with_ext(&root.join("macos/Shared"), "swift")?;
    let mut sources = files_with_ext(&src, "swift")?;
    sources.extend(shared.iter().cloned());
    run(&mut swiftc(
        debug,
        APP_NAME,
        &gen_dir,
        &lib,
        &sources,
        &["Cocoa", "InputMethodKit", "Carbon"],
        &contents.join("MacOS").join(APP_NAME),
    ))?;

    // 設定 App：輸入法沒辦法在自己的視窗裡打字，設定畫面獨立成另一個 App，包在輸入法 bundle 裡。
    println!("==> 編譯設定 App");
    let settings_src = root.join("macos/HiImeSettings");
    let settings_app = contents
        .join("Applications")
        .join(format!("{SETTINGS_NAME}.app"));
    let settings_contents = settings_app.join("Contents");
    create_dir(&settings_contents.join("MacOS"))?;
    let mut sources = files_with_ext(&settings_src, "swift")?;
    sources.extend(shared);
    run(&mut swiftc(
        debug,
        SETTINGS_NAME,
        &gen_dir,
        &lib,
        &sources,
        &["Cocoa", "SwiftUI"],
        &settings_contents.join("MacOS").join(SETTINGS_NAME),
    ))?;
    // 版本號跟著輸入法的 Info.plist，release 只要改一個地方。
    let main_plist = read(&src.join("Info.plist"))?;
    let mut settings_plist = read(&settings_src.join("Info.plist"))?;
    for key in ["CFBundleShortVersionString", "CFBundleVersion"] {
        settings_plist = set_plist_string(&settings_plist, key, plist_string(&main_plist, key)?)?;
    }
    write(&settings_contents.join("Info.plist"), &settings_plist)?;

    println!("==> 組成 app bundle");
    let resources = contents.join("Resources");
    copy(&src.join("Info.plist"), &contents.join("Info.plist"))?;
    for lproj in
        fs::read_dir(src.join("Resources")).map_err(|e| format!("無法讀取 Resources：{e}"))?
    {
        let path = lproj.map_err(|e| e.to_string())?.path();
        if path.extension().is_some_and(|e| e == "lproj") {
            run(Command::new("ditto")
                .arg(&path)
                .arg(resources.join(path.file_name().unwrap())))?;
        }
    }
    copy(
        &root.join("data/bpmf/mcbopomofo-data.txt"),
        &resources.join("mcbopomofo-data.txt"),
    )?;
    // 內建詞語檔（cargo xtask fetch-words 產生）放在詞庫旁的 words/。
    let words = resources.join("words");
    create_dir(&words)?;
    for file in files_with_ext(&root.join("data/words"), "txt")? {
        copy(&file, &words.join(file.file_name().unwrap()))?;
    }
    // 隨附授權與第三方聲明（McBopomofo 詞庫為 MIT、UniFFI 為 MPL-2.0）。
    copy(&root.join("LICENSE"), &resources.join("LICENSE"))?;
    copy(&root.join("NOTICE"), &resources.join("NOTICE"))?;
    for (icon, glyph) in [("Bopomofo.tiff", "注"), ("Cin.tiff", "碼")] {
        run(Command::new("swift")
            .arg(root.join("scripts/make-icon.swift"))
            .arg(resources.join(icon))
            .arg(glyph))?;
    }

    println!("==> 簽章");
    // 固定簽章身分，Keychain 的「永遠允許」才不會因 ad-hoc 簽章每次重建而失效。
    let identity = match signing_identity()? {
        Some(identity) => {
            println!("簽章身分：{identity}");
            identity
        }
        None => {
            println!(
                "⚠ 找不到可用的程式碼簽章身分，改用 ad-hoc 簽章（重建後 Keychain 授權會失效）"
            );
            "-".to_string()
        }
    };
    // 先簽裡面的設定 App，再簽外層，外層的封印才會包含簽好的設定 App。
    run(Command::new("codesign")
        .args(["--force", "--sign", &identity])
        .arg(&settings_app))?;
    run(Command::new("codesign")
        .args(["--force", "--sign", &identity])
        .arg(&app))?;

    println!("✓ {}", app.display());
    Ok(app)
}

/// 編譯一個 Swift 執行檔，連結 Rust 核心的 staticlib 與 UniFFI 綁定。
fn swiftc(
    debug: bool,
    module: &str,
    gen_dir: &Path,
    lib: &Path,
    sources: &[PathBuf],
    frameworks: &[&str],
    output: &Path,
) -> Command {
    let mut cmd = Command::new("swiftc");
    // -swift-version 5：UniFFI 產生的程式碼與 IMK 子類別不符合 Swift 6 的嚴格並行檢查。
    cmd.args(["-swift-version", "5", "-module-name", module]);
    cmd.args(if debug {
        &["-Onone", "-g"][..]
    } else {
        &["-O"][..]
    });
    cmd.arg("-target")
        .arg(format!("{}-apple-macos{DEPLOYMENT_TARGET}", swift_arch()))
        .arg("-Xcc")
        .arg(format!(
            "-fmodule-map-file={}",
            gen_dir.join("module.modulemap").display()
        ))
        .arg("-I")
        .arg(gen_dir)
        .arg(gen_dir.join("hiime_ffi.swift"))
        .args(sources)
        // 直接給 .a 的完整路徑，確保靜態連結。系統函式庫清單取自
        // `cargo rustc -p hiime-ffi --crate-type staticlib -- --print native-static-libs`。
        .arg(lib);
    for framework in frameworks {
        cmd.args(["-framework", framework]);
    }
    cmd.args([
        "-framework",
        "Security",
        "-framework",
        "CoreFoundation",
        "-liconv",
    ])
    // Apple 內建模型（macOS 26 起）：weak 連結，macOS 13–25 沒有這個 framework 也能啟動。
    .args([
        "-Xlinker",
        "-weak_framework",
        "-Xlinker",
        "FoundationModels",
    ])
    .arg("-o")
    .arg(output)
    .env("MACOSX_DEPLOYMENT_TARGET", DEPLOYMENT_TARGET);
    cmd
}

/// 簽章身分：`HIIME_SIGN_IDENTITY` 優先（設成 `-` 強制 ad-hoc），否則取鑰匙圈第一個有效的
/// Apple Development 身分。
fn signing_identity() -> Result<Option<String>> {
    if let Ok(identity) = env::var("HIIME_SIGN_IDENTITY") {
        let identity = identity.trim().to_string();
        return Ok(if identity.is_empty() || identity == "-" {
            None
        } else {
            Some(identity)
        });
    }
    let listing =
        output(Command::new("security").args(["find-identity", "-v", "-p", "codesigning"]))?;
    Ok(pick_identity(&listing))
}

/// 從 `security find-identity -v` 的輸出挑出第一個 Apple Development 身分（回傳其 SHA-1，
/// 同名多張憑證時不會歧義）。
fn pick_identity(listing: &str) -> Option<String> {
    listing.lines().find_map(|line| {
        if !line.contains("\"Apple Development:") || line.contains("CSSMERR_") {
            return None;
        }
        let hash = line.split_whitespace().nth(1)?;
        (hash.len() == 40 && hash.chars().all(|c| c.is_ascii_hexdigit())).then(|| hash.to_string())
    })
}

fn existing_app() -> Result<PathBuf> {
    let app = app_path();
    if app.exists() {
        Ok(app)
    } else {
        Err(format!("找不到 {}，請拿掉 --skip-build", app.display()))
    }
}

// ---------------------------------------------------------------- install

/// 先複製到暫存位置再替換，複製失敗時舊版仍可用；換好後才結束舊行程，系統下次使用時載入新版。
fn install_app(app: &Path) -> Result {
    let home = env::var("HOME").map_err(|_| "找不到 HOME")?;
    let dir = Path::new(&home).join("Library/Input Methods");
    let dest = dir.join(format!("{APP_NAME}.app"));
    let staging = dir.join(format!("{APP_NAME}.app.new"));
    create_dir(&dir)?;
    remove_if_exists(&staging)?;
    run(Command::new("ditto").arg(app).arg(&staging))?;
    remove_if_exists(&dest)?;
    fs::rename(&staging, &dest).map_err(|e| format!("無法改名為 {}：{e}", dest.display()))?;
    stop_running_app();
    register_input_source(&dest);
    println!("✓ 已安裝到 {}", dest.display());
    println!(
        "  第一次安裝要到「系統設定 → 鍵盤 → 輸入方式」加入 HiIme；清單沒出現或仍是舊版時請登出再登入。"
    );
    Ok(())
}

/// 請系統重新讀取 bundle 的登錄資料。不做的話，系統會沿用舊版的模式清單直到重新登入，
/// 例如加入「HiIme 注音」卻被記成字根表模式、注音模式選不到。只登錄不啟用，輸入法清單不變。
/// 失敗只警告：檔案已裝好，登出再登入一樣會更新。
fn register_input_source(app: &Path) {
    let script = root().join("scripts/register-input-source.swift");
    match Command::new("swift").arg(&script).arg(app).output() {
        Ok(o) if o.status.success() => println!("✓ 已請系統重新讀取輸入法登錄資料"),
        Ok(o) => eprintln!(
            "⚠ 無法重新登錄輸入法，必要時請登出再登入：{}",
            String::from_utf8_lossy(&o.stderr).trim()
        ),
        Err(e) => eprintln!("⚠ 無法執行 swift，必要時請登出再登入：{e}"),
    }
}

/// 結束執行中的 HiIme 與設定 App，系統下次使用輸入法時載入新版（設定 App 執行檔已被換掉）。
/// macOS 的 killall 預設就完全比對行程名稱（不支援 GNU 的 `-x`）；沒有在跑時不算錯誤。
fn stop_running_app() {
    for name in [APP_NAME, SETTINGS_NAME] {
        match Command::new("killall").arg(name).output() {
            Ok(o) if o.status.success() => println!("✓ 已結束執行中的 {name}"),
            Ok(o) => {
                let err = String::from_utf8_lossy(&o.stderr);
                if !err.contains("No matching processes") {
                    eprintln!("⚠ 無法結束執行中的 {name}：{}", err.trim());
                }
            }
            Err(e) => eprintln!("⚠ 無法執行 killall：{e}"),
        }
    }
}

// ---------------------------------------------------------------- uninstall

/// 0.3.0（含）以前的 pkg 裝在這裡；現在的 pkg 裝到家目錄。
const SYSTEM_INPUT_METHODS: &str = "/Library/Input Methods";
/// pkg 的識別碼，也是安裝收據的名稱。
const PKG_ID: &str = "org.hiime.inputmethod.HiIme.pkg";
/// Keychain 一般密碼項目的帳號（與 Swift 的 `Keychain.account`、核心的設定一致）。
const KEYCHAIN_ACCOUNT: &str = "hiime";

/// 移除兩處安裝的 app 與 pkg 收據；`purge` 時再刪設定目錄與 Keychain 裡帳號為 `hiime` 的項目。
/// 先列出要刪的項目並確認，沒有東西可刪時直接結束。
fn uninstall(purge: bool, yes: bool) -> Result {
    let home = PathBuf::from(env::var("HOME").map_err(|_| "找不到 HOME")?);
    let user_dir = home.join("Library/Input Methods");
    let user_items: Vec<PathBuf> = [
        user_dir.join(format!("{APP_NAME}.app")),
        user_dir.join(format!("{APP_NAME}.app.new")),
    ]
    .into_iter()
    .filter(|p| fs::symlink_metadata(p).is_ok())
    .collect();
    let system_app = Path::new(SYSTEM_INPUT_METHODS).join(format!("{APP_NAME}.app"));
    let system_app = fs::symlink_metadata(&system_app)
        .is_ok()
        .then_some(system_app);
    // 收據記在安裝的 volume：現在的 pkg 在家目錄，舊版 pkg 在 `/`。
    let has_receipt = |volume: &Path| {
        Command::new("pkgutil")
            .arg("--volume")
            .arg(volume)
            .args(["--pkg-info", PKG_ID])
            .output()
            .is_ok_and(|o| o.status.success())
    };
    let user_receipt = has_receipt(&home);
    let system_receipt = has_receipt(Path::new("/"));
    let config_dir = home.join("Library/Application Support").join(APP_NAME);
    let config_dir = (purge && fs::symlink_metadata(&config_dir).is_ok()).then_some(config_dir);
    let services = if purge {
        keychain_services(&output(Command::new("security").arg("dump-keychain"))?)
    } else {
        Vec::new()
    };

    let mut plan: Vec<String> = user_items.iter().map(|p| p.display().to_string()).collect();
    if user_receipt {
        plan.push(format!("pkg 收據 {PKG_ID}（家目錄）"));
    }
    if let Some(app) = &system_app {
        plan.push(format!("{}（sudo）", app.display()));
    }
    if system_receipt {
        plan.push(format!("舊版 pkg 收據 {PKG_ID}（sudo）"));
    }
    if let Some(dir) = &config_dir {
        plan.push(format!("{}（設定檔）", dir.display()));
    }
    plan.extend(
        services
            .iter()
            .map(|s| format!("Keychain「{s}」（帳號 {KEYCHAIN_ACCOUNT}）")),
    );
    if plan.is_empty() {
        println!("沒有找到已安裝的 {APP_NAME}");
        return Ok(());
    }
    println!("即將移除：");
    for item in &plan {
        println!("  - {item}");
    }
    if !purge {
        println!("（設定檔與 Keychain 的 API key 保留；要一併刪除請加 --purge）");
    }
    if !yes && !confirm("確定移除？", false)? {
        return Err("已取消".into());
    }

    // 先結束行程，避免刪掉 bundle 後舊行程還在跑。
    stop_running_app();
    for path in &user_items {
        remove_if_exists(path)?;
        println!("✓ 已刪除 {}", path.display());
    }
    if user_receipt {
        run(Command::new("pkgutil")
            .arg("--volume")
            .arg(&home)
            .args(["--forget", PKG_ID]))?;
    }
    if let Some(app) = &system_app {
        run(Command::new("sudo").args(["rm", "-rf", "--"]).arg(app))?;
        println!("✓ 已刪除 {}", app.display());
    }
    if system_receipt {
        run(Command::new("sudo").args(["pkgutil", "--forget", PKG_ID]))?;
    }
    if let Some(dir) = &config_dir {
        remove_if_exists(dir)?;
        println!("✓ 已刪除 {}", dir.display());
    }
    for service in &services {
        run(Command::new("security").args([
            "delete-generic-password",
            "-s",
            service,
            "-a",
            KEYCHAIN_ACCOUNT,
        ]))?;
    }
    println!(
        "✓ 已移除 {APP_NAME}。請到「系統設定 → 鍵盤 → 輸入方式」確認清單已無 HiIme，仍出現時登出再登入。"
    );
    Ok(())
}

/// 從 `security dump-keychain`（不含 `-d`，不讀密碼）的輸出取出帳號為 `hiime` 的一般密碼
/// 項目的服務名稱，去重並保持順序。服務名稱含非 ASCII 字元時輸出為 `0x<hex>  "..."`，以 hex 解碼。
fn keychain_services(dump: &str) -> Vec<String> {
    let mut services = Vec::new();
    for entry in dump.split("keychain: ").skip(1) {
        if !entry.contains("class: \"genp\"") {
            continue;
        }
        let attr = |name: &str| {
            let prefix = format!("\"{name}\"<blob>=");
            entry
                .lines()
                .find_map(|l| l.trim().strip_prefix(prefix.as_str()))
                .and_then(parse_blob)
        };
        if attr("acct").as_deref() != Some(KEYCHAIN_ACCOUNT) {
            continue;
        }
        if let Some(service) = attr("svce")
            && !services.contains(&service)
        {
            services.push(service);
        }
    }
    services
}

/// `"text"` 或 `0x<hex>  "escaped"`；`<NULL>` 為 None。
fn parse_blob(value: &str) -> Option<String> {
    if let Some(hex) = value.strip_prefix("0x") {
        let hex = hex.split_whitespace().next()?;
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
            .collect::<Option<Vec<u8>>>()?;
        return String::from_utf8(bytes).ok();
    }
    let inner = value.strip_prefix('"')?.strip_suffix('"')?;
    Some(inner.to_string())
}

// ---------------------------------------------------------------- check

fn check() -> Result {
    run(cargo_cmd().args(["fmt", "--all", "--check"]))?;
    run(cargo_cmd().args([
        "clippy",
        "--workspace",
        "--all-targets",
        "--",
        "-D",
        "warnings",
    ]))?;
    run(cargo_cmd().args(["test", "--workspace"]))?;
    if cargo_cmd()
        .args(["deny", "--version"])
        .output()
        .is_ok_and(|o| o.status.success())
    {
        run(cargo_cmd().args(["deny", "check", "licenses"]))?;
    } else {
        return Err("找不到 cargo-deny，請先 `cargo install cargo-deny --locked`".into());
    }
    println!("✓ 檢查全部通過");
    Ok(())
}

// ---------------------------------------------------------------- clean

fn clean() -> Result {
    let root = root();
    let mut removed = 0;
    for path in [build_dir(), target_dir()] {
        if !is_removable(&path, &root) {
            return Err(format!("拒絕刪除 {}（路徑不安全）", path.display()));
        }
        if fs::symlink_metadata(&path).is_err() {
            continue;
        }
        remove_if_exists(&path)?;
        println!("✓ 已刪除 {}", path.display());
        removed += 1;
    }
    if removed == 0 {
        println!("沒有需要清除的項目");
    }
    Ok(())
}

/// `CARGO_TARGET_DIR` 可被覆寫，避免誤設成根目錄、家目錄或專案本身而整個刪掉。
fn is_removable(path: &Path, root: &Path) -> bool {
    let home = env::var_os("HOME").map(PathBuf::from);
    path.is_absolute()
        && path.components().count() > 2
        && path != root
        && !root.starts_with(path)
        && home.as_deref() != Some(path)
}

// ---------------------------------------------------------------- publish

/// 打包成 pkg：安裝到目前使用者的 ~/Library/Input Methods（不需要管理員權限），
/// 安裝後結束舊的 HiIme 行程。
fn publish(skip_build: bool, install: Option<bool>) -> Result<PathBuf> {
    let app = if skip_build {
        existing_app()?
    } else {
        build(false)?
    };
    let pkg = make_pkg(&app)?;
    println!("✓ {}", pkg.display());

    let install = match install {
        Some(answer) => answer,
        None => confirm(
            "要同時安裝到這台 Mac 的 ~/Library/Input Methods 嗎？",
            false,
        )?,
    };
    if install {
        install_app(&app)?;
    }
    Ok(pkg)
}

fn make_pkg(app: &Path) -> Result<PathBuf> {
    let version = current_version()?;
    let work = build_dir().join("pkg-work");
    let staging = work.join("root");
    let scripts = work.join("scripts");
    let component = work.join("component.plist");
    let pkg = build_dir().join(format!("{APP_NAME}-{version}-{}.pkg", arch()));

    remove_if_exists(&work)?;
    create_dir(&staging)?;
    create_dir(&scripts)?;
    run(Command::new("ditto")
        .arg(app)
        .arg(staging.join(format!("{APP_NAME}.app"))))?;

    // 不可重定位：否則 Installer 找到同 bundle id 的其他副本（例如 build/ 裡的）時會改去更新
    // 那份，而不是裝到 ~/Library/Input Methods。
    run(Command::new("pkgbuild")
        .arg("--analyze")
        .arg("--root")
        .arg(&staging)
        .arg(&component))?;
    run(Command::new("plutil")
        .args(["-replace", "0.BundleIsRelocatable", "-bool", "NO"])
        .arg(&component))?;

    let postinstall = scripts.join("postinstall");
    write(
        &postinstall,
        "#!/bin/sh\n# 結束舊版行程，系統下次使用輸入法時載入新版。\n/usr/bin/killall HiIme 2>/dev/null || true\nexit 0\n",
    )?;
    run(Command::new("chmod").arg("755").arg(&postinstall))?;

    let component_pkg = work.join(COMPONENT_PKG);
    run(Command::new("pkgbuild")
        .arg("--root")
        .arg(&staging)
        .arg("--component-plist")
        .arg(&component)
        .arg("--scripts")
        .arg(&scripts)
        .args(["--identifier", PKG_ID, "--version", &version.to_string()])
        // 相對於安裝的 volume；distribution 限定家目錄，所以實際是 ~/Library/Input Methods。
        .args(["--install-location", "/Library/Input Methods"])
        .arg(&component_pkg))?;

    // 單獨的 component pkg 只能裝到系統，要包一層 distribution 才能指定裝到家目錄。
    let distribution = work.join("distribution.xml");
    write(&distribution, &distribution_xml(&version))?;
    let mut cmd = Command::new("productbuild");
    cmd.arg("--distribution")
        .arg(&distribution)
        .arg("--package-path")
        .arg(&work);
    match env::var("HIIME_INSTALLER_IDENTITY").map(|s| s.trim().to_string()) {
        Ok(identity) if !identity.is_empty() => {
            cmd.args(["--sign", &identity]);
        }
        _ => println!(
            "⚠ 未設定 HIIME_INSTALLER_IDENTITY，pkg 不簽章，雙擊會被 Gatekeeper 擋下；\
             請用 installer -pkg <pkg> -target CurrentUserHomeDirectory 安裝"
        ),
    }
    run(cmd.arg(&pkg))?;
    remove_if_exists(&work)?;
    Ok(pkg)
}

const COMPONENT_PKG: &str = "component.pkg";

/// 只允許裝到目前使用者的家目錄，Installer 就不會要求管理員密碼。
fn distribution_xml(version: &Version) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<installer-gui-script minSpecVersion="2">
    <title>{APP_NAME}</title>
    <domains enable_anywhere="false" enable_currentUserHome="true" enable_localSystem="false"/>
    <options customize="never" require-scripts="false" hostArchitectures="{arch}"/>
    <choices-outline>
        <line choice="default"/>
    </choices-outline>
    <choice id="default" title="{APP_NAME}">
        <pkg-ref id="{PKG_ID}"/>
    </choice>
    <pkg-ref id="{PKG_ID}" version="{version}">{COMPONENT_PKG}</pkg-ref>
</installer-gui-script>
"#,
        arch = swift_arch()
    )
}

// ---------------------------------------------------------------- push

fn push(message: Option<String>) -> Result {
    ensure_repo()?;
    if let Some(message) = message {
        git(&["add", "-A"])?;
        if git_ok(&["diff", "--cached", "--quiet"]) {
            println!("沒有需要 commit 的變更");
        } else {
            git(&["commit", "-m", &message])?;
        }
    } else if !git_out(&["status", "--porcelain"])?.is_empty() {
        println!("⚠ 工作目錄有未 commit 的變更，只會推送已 commit 的內容（可用 -m 一併 commit）");
    }
    git(&["push", "-u", "origin", &format!("HEAD:{BRANCH}")])
}

/// 第一次使用時建立 git repo 並接上遠端既有的歷史（保留遠端已有的檔案，例如 LICENSE）。
fn ensure_repo() -> Result {
    let root = root();
    if !root.join(".git").exists() {
        println!("初始化 git repo 並連結 {REPO_URL}");
        git(&["init", "-b", BRANCH])?;
    }
    match git_out(&["remote", "get-url", "origin"]) {
        Ok(url) if url == REPO_URL => {}
        Ok(url) => println!("⚠ origin 指向 {url}，不是 {REPO_URL}"),
        Err(_) => git(&["remote", "add", "origin", REPO_URL])?,
    }
    git(&["fetch", "--tags", "origin"])?;

    let has_head = git_ok(&["rev-parse", "--verify", "--quiet", "HEAD"]);
    let remote_ref = format!("origin/{BRANCH}");
    if !has_head && git_ok(&["rev-parse", "--verify", "--quiet", &remote_ref]) {
        // 以遠端歷史為基底，保留本機檔案；本機沒有的遠端檔案取回來。
        git(&["reset", "--mixed", &remote_ref])?;
        let missing = git_out(&["ls-files", "--deleted"])?;
        for file in missing.lines().filter(|l| !l.is_empty()) {
            git(&["checkout", "--", file])?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- version

fn version() -> Result {
    let current = current_version()?;
    println!("目前版本：{current}");

    let Some(log) = commits_since_last_tag()? else {
        let next = current.bump(Bump::Patch);
        println!("尚未有任何 commit，無法分析；建議下個版本：{next}");
        println!("\n  cargo xtask release {next}");
        return Ok(());
    };

    match &log.tag {
        Some(tag) => println!("上一個 tag：{tag}（之後 {} 個 commit）", log.subjects.len()),
        None => println!("尚無版本 tag（共 {} 個 commit）", log.subjects.len()),
    }
    if log.subjects.is_empty() && log.tag.is_some() {
        println!("自上次 release 後沒有新的 commit");
    }

    let (bump, reason) = suggest(&current, &log);
    let next = current.bump(bump);
    println!("建議下個版本：{next}（{reason}）");
    println!("\n建議：\n  cargo xtask release {next}");
    println!("\n其他選擇：");
    for (label, b) in [
        ("patch", Bump::Patch),
        ("minor", Bump::Minor),
        ("major", Bump::Major),
    ] {
        let v = current.bump(b);
        if v != next {
            println!("  cargo xtask release {v}    # {label}");
        }
    }
    Ok(())
}

struct CommitLog {
    tag: Option<String>,
    subjects: Vec<String>,
    breaking: bool,
}

fn commits_since_last_tag() -> Result<Option<CommitLog>> {
    if !root().join(".git").exists() || !git_ok(&["rev-parse", "--verify", "--quiet", "HEAD"]) {
        return Ok(None);
    }
    let tag = git_out(&["describe", "--tags", "--abbrev=0", "--match", "v[0-9]*"]).ok();
    let range = tag
        .as_ref()
        .map_or("HEAD".to_string(), |t| format!("{t}..HEAD"));
    let raw = git_out(&["log", "--format=%s%x1f%b%x1e", &range])?;
    let mut subjects = Vec::new();
    let mut breaking = false;
    for entry in raw.split('\x1e').map(str::trim).filter(|e| !e.is_empty()) {
        let (subject, body) = entry.split_once('\x1f').unwrap_or((entry, ""));
        breaking |= is_breaking(subject) || body.contains("BREAKING CHANGE");
        subjects.push(subject.to_string());
    }
    Ok(Some(CommitLog {
        tag,
        subjects,
        breaking,
    }))
}

/// Conventional Commits 的 `type!:` 或 `type(scope)!:`。
fn is_breaking(subject: &str) -> bool {
    subject
        .split_once(':')
        .is_some_and(|(head, _)| head.ends_with('!') && !head.contains(' '))
}

fn suggest(current: &Version, log: &CommitLog) -> (Bump, &'static str) {
    let feat = log.subjects.iter().any(|s| s.starts_with("feat"));
    match (log.breaking, feat, current.major) {
        (true, _, 0) => (Bump::Minor, "有破壞性變更，0.x 階段升 minor"),
        (true, _, _) => (Bump::Major, "有破壞性變更"),
        (false, true, _) => (Bump::Minor, "有新功能 feat"),
        _ => (Bump::Patch, "僅修正或維護"),
    }
}

// ---------------------------------------------------------------- release

fn release(spec: &str, install: bool, yes: bool) -> Result {
    let current = current_version()?;
    let next = match spec {
        "patch" => current.bump(Bump::Patch),
        "minor" => current.bump(Bump::Minor),
        "major" => current.bump(Bump::Major),
        v => Version::parse(v.strip_prefix('v').unwrap_or(v))?,
    };
    if next <= current {
        return Err(format!("新版本 {next} 必須大於目前版本 {current}"));
    }
    let tag = format!("v{next}");

    // 事前檢查：避免升版後才發現無法推送。
    ensure_repo()?;
    if !git_out(&["status", "--porcelain"])?.is_empty() {
        return Err(
            "工作目錄有未 commit 的變更，請先 commit（或 `cargo xtask push -m ...`）".into(),
        );
    }
    let branch = git_out(&["rev-parse", "--abbrev-ref", "HEAD"])?;
    if branch != BRANCH {
        return Err(format!("請在 {BRANCH} 分支上 release（目前在 {branch}）"));
    }
    if git_ok(&[
        "rev-parse",
        "--verify",
        "--quiet",
        &format!("origin/{BRANCH}"),
    ]) {
        let behind = git_out(&["rev-list", "--count", &format!("HEAD..origin/{BRANCH}")])?;
        if behind != "0" {
            return Err(format!(
                "本機落後 origin/{BRANCH} {behind} 個 commit，請先同步"
            ));
        }
    }
    if git_ok(&[
        "rev-parse",
        "--verify",
        "--quiet",
        &format!("refs/tags/{tag}"),
    ]) {
        return Err(format!("tag {tag} 已存在"));
    }
    run(Command::new("gh").args(["auth", "status"]))?;

    println!(
        "\n即將發佈 {APP_NAME} {current} → {next}：檢查、建置 pkg、commit、push、tag {tag}、建立 GitHub Release"
    );
    if !yes && !confirm("確定繼續？", false)? {
        return Err("已取消".into());
    }

    check()?;
    set_version(&next)?;
    let pkg = match publish(false, Some(install)) {
        Ok(pkg) => pkg,
        Err(err) => {
            println!("建置失敗，還原版本號");
            let mut args = vec!["checkout", "--"];
            args.extend(VERSION_FILES);
            git(&args)?;
            return Err(err);
        }
    };

    let mut add = vec!["add", "--"];
    add.extend(VERSION_FILES);
    git(&add)?;
    git(&["commit", "-m", &format!("chore(release): {tag}")])?;
    git(&["push", "origin", &format!("HEAD:{BRANCH}")])?;
    git(&["tag", "-a", &tag, "-m", &format!("{APP_NAME} {tag}")])?;
    git(&["push", "origin", &tag])?;
    run(Command::new("gh")
        .args([
            "release",
            "create",
            &tag,
            "--repo",
            REPO_SLUG,
            "--verify-tag",
            "--generate-notes",
            "--title",
        ])
        .arg(format!("{APP_NAME} {tag}"))
        .arg(&pkg))?;

    println!("\n✓ 已發佈 {tag}：https://github.com/{REPO_SLUG}/releases/tag/{tag}");
    Ok(())
}

fn set_version(next: &Version) -> Result {
    let root = root();
    let cargo_toml = root.join("Cargo.toml");
    write(&cargo_toml, &bump_cargo_toml(&read(&cargo_toml)?, next)?)?;
    let cargo_lock = root.join("Cargo.lock");
    let mut lock = read(&cargo_lock)?;
    for name in LOCK_PACKAGES {
        lock = bump_cargo_lock(&lock, name, next)?;
    }
    write(&cargo_lock, &lock)?;
    let plist = root.join(INFO_PLIST);
    let mut text = read(&plist)?;
    for key in ["CFBundleShortVersionString", "CFBundleVersion"] {
        text = set_plist_string(&text, key, &next.to_string())?;
    }
    write(&plist, &text)?;
    println!("✓ 版本號已更新為 {next}");
    Ok(())
}

/// 只改 `[workspace.package]` 區段的 version，相依套件的版本不動。
fn bump_cargo_toml(text: &str, next: &Version) -> Result<String> {
    let mut in_package = false;
    let mut done = false;
    let lines: Vec<String> = text
        .lines()
        .map(|line| {
            let trimmed = line.trim();
            if trimmed.starts_with('[') {
                in_package = trimmed == "[workspace.package]";
            } else if in_package
                && !done
                && trimmed
                    .split('=')
                    .next()
                    .is_some_and(|k| k.trim() == "version")
            {
                done = true;
                return format!("version = \"{next}\"");
            }
            line.to_string()
        })
        .collect();
    if !done {
        return Err("Cargo.toml 的 [workspace.package] 找不到 version".into());
    }
    Ok(lines.join("\n") + "\n")
}

fn bump_cargo_lock(lock: &str, name: &str, next: &Version) -> Result<String> {
    let marker = format!("name = \"{name}\"\nversion = \"");
    let start = lock
        .find(&marker)
        .ok_or(format!("Cargo.lock 找不到 {name}"))?
        + marker.len();
    let end = start + lock[start..].find('"').ok_or("Cargo.lock 格式不符")?;
    Ok(format!("{}{next}{}", &lock[..start], &lock[end..]))
}

/// Info.plist 中 `<key>K</key>` 之後第一個 `<string>` 的值所在範圍。
fn plist_string_range(text: &str, key: &str) -> Result<(usize, usize)> {
    let key_tag = format!("<key>{key}</key>");
    let after_key = text
        .find(&key_tag)
        .ok_or(format!("Info.plist 找不到 {key}"))?
        + key_tag.len();
    let open = after_key
        + text[after_key..]
            .find("<string>")
            .ok_or(format!("Info.plist 的 {key} 不是字串"))?;
    let start = open + "<string>".len();
    let end = start
        + text[start..]
            .find("</string>")
            .ok_or("Info.plist 格式不符")?;
    if !text[after_key..open].trim().is_empty() {
        return Err(format!("Info.plist 的 {key} 不是字串"));
    }
    Ok((start, end))
}

fn plist_string<'a>(text: &'a str, key: &str) -> Result<&'a str> {
    let (start, end) = plist_string_range(text, key)?;
    Ok(&text[start..end])
}

fn set_plist_string(text: &str, key: &str, value: &str) -> Result<String> {
    let (start, end) = plist_string_range(text, key)?;
    Ok(format!("{}{value}{}", &text[..start], &text[end..]))
}

// ---------------------------------------------------------------- version model

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Version {
    major: u64,
    minor: u64,
    patch: u64,
}

#[derive(Clone, Copy)]
enum Bump {
    Patch,
    Minor,
    Major,
}

impl Version {
    fn parse(text: &str) -> Result<Self> {
        let parts: Vec<&str> = text.trim().split('.').collect();
        let num = |s: &str| {
            s.parse::<u64>()
                .map_err(|_| format!("版本號格式應為 X.Y.Z：`{text}`"))
        };
        match parts.as_slice() {
            [a, b, c] => Ok(Self {
                major: num(a)?,
                minor: num(b)?,
                patch: num(c)?,
            }),
            _ => Err(format!("版本號格式應為 X.Y.Z：`{text}`")),
        }
    }

    fn bump(self, bump: Bump) -> Self {
        match bump {
            Bump::Patch => Self {
                patch: self.patch + 1,
                ..self
            },
            Bump::Minor => Self {
                minor: self.minor + 1,
                patch: 0,
                ..self
            },
            Bump::Major => Self {
                major: self.major + 1,
                minor: 0,
                patch: 0,
            },
        }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

fn current_version() -> Result<Version> {
    let root = root();
    let cargo = read(&root.join("Cargo.toml"))?
        .lines()
        .skip_while(|l| l.trim() != "[workspace.package]")
        .find_map(|l| {
            let (key, value) = l.split_once('=')?;
            (key.trim() == "version").then(|| value.trim().trim_matches('"').to_string())
        })
        .ok_or("Cargo.toml 的 [workspace.package] 找不到 version")?;
    let plist = read(&root.join(INFO_PLIST))?;
    let bundle = plist_string(&plist, "CFBundleShortVersionString")?;
    if bundle != cargo {
        return Err(format!(
            "版本號不一致：Cargo.toml {cargo}、Info.plist {bundle}"
        ));
    }
    Version::parse(&cargo)
}

// ---------------------------------------------------------------- fetch-words

/// OpenCC 固定在這個 commit，重新產生時資料才不會無聲改變。要更新就改這裡再執行 fetch-words。
const OPENCC_COMMIT: &str = "f1b731286914cacc4cd0c3ce636feaa8f186929a";
/// 上市、上櫃、興櫃公司基本資料的 OpenAPI 網址與公司簡稱欄位。
const COMPANY_SOURCES: [(&str, &str); 3] = [
    (
        "https://openapi.twse.com.tw/v1/opendata/t187ap03_L",
        "公司簡稱",
    ),
    (
        "https://www.tpex.org.tw/openapi/v1/mopsfin_t187ap03_O",
        "CompanyAbbreviation",
    ),
    (
        "https://www.tpex.org.tw/openapi/v1/mopsfin_t187ap03_R",
        "CompanyAbbreviation",
    ),
];
/// 台灣常用的異體字（秘書、恒耀國際、晒衣服），OpenCC 列為簡體，但不當成簡體字擋掉。人工維護。
const TW_COMMON_VARIANTS: [char; 14] = [
    '秘', '恒', '晒', '霉', '洒', '虱', '肴', '痒', '凄', '栖', '炖', '昵', '咤', '庄',
];
/// TWPhrases 的鍵裡台灣也常用的詞（設備、項目、發送），不放進大陸用語拒收清單。人工維護；
/// 拿不準的不放，避免大陸用語混進來。
const TW_ALSO_USED: [&str; 43] = [
    "保存",
    "像素",
    "公元",
    "函數",
    "分區",
    "刷新",
    "前列腺",
    "卸載",
    "參數",
    "呼出",
    "圖像",
    "奔馳",
    "字體",
    "局部",
    "局部性",
    "屏蔽",
    "性能",
    "截取",
    "拋出",
    "持久性",
    "掛斷",
    "擴展",
    "映射",
    "查看",
    "添加",
    "溢出",
    "登錄",
    "發佈",
    "發送",
    "禁用",
    "聯繫",
    "聲明",
    "自行車",
    "萬象",
    "觸摸",
    "設備",
    "註銷",
    "調度",
    "調製",
    "通信",
    "連接",
    "項目",
    "類型",
];
const OGDL: &str = "政府資料開放授權條款第 1 版 https://data.gov.tw/license";
const APACHE: &str = "Apache-2.0（OpenCC，全文見 NOTICE）";

/// 抓公司簡稱與 OpenCC 字典，產生 data/words/ 的四個檔，最後印出疑似污染的詞供人工檢查。
fn fetch_words() -> Result {
    let date = output(Command::new("date").arg("+%Y-%m-%d"))?;
    let generated = "產生方式：cargo run -p xtask -- fetch-words（請勿手動編輯）";

    let mut names = Vec::new();
    for (url, key) in COMPANY_SOURCES {
        names.extend(json_string_field(&curl(url)?, key)?);
    }
    let companies = company_names(names);

    let tw_url = opencc_url("TWPhrases.txt");
    let st_url = opencc_url("STCharacters.txt");
    let variants_url = opencc_url("TWVariants.txt");
    let tw_text = curl(&tw_url)?;
    let tw = opencc_entries(&tw_text);
    let simplified = simplified_chars(
        &opencc_entries(&curl(&st_url)?),
        &opencc_entries(&curl(&variants_url)?),
    );
    let mut phrases = tw_phrases(&tw);
    let dropped: Vec<String> = phrases
        .iter()
        .filter(|w| has_any_char(w, &simplified))
        .cloned()
        .collect();
    phrases.retain(|w| !dropped.contains(w));
    let mainland = mainland_terms(&tw, &phrases);

    let dir = root().join("data/words");
    create_dir(&dir)?;
    let company_urls: Vec<&str> = COMPANY_SOURCES.iter().map(|(url, _)| *url).collect();
    let outputs = [
        (
            "tw-companies.txt",
            vec![
                "上市、上櫃、興櫃公司簡稱".to_string(),
                format!("來源：{}", company_urls.join(" ")),
                "提供機關：金融監督管理委員會證券期貨局（資料由臺灣證券交易所、證券櫃檯買賣中心提供）"
                    .to_string(),
                format!("授權：{OGDL}"),
            ],
            &companies,
        ),
        (
            "tw-phrases.txt",
            vec![
                "台灣用語：擷取自 OpenCC TWPhrases.txt 每行的第一個值，已修改（去重排序、排除含簡體字的詞）".to_string(),
                format!("來源：{tw_url}"),
                format!("授權：{APACHE}"),
            ],
            &phrases,
        ),
        (
            "mainland-terms.txt",
            vec![
                "大陸用語拒收清單：擷取自 OpenCC TWPhrases.txt 的鍵，已修改（排除列在同一行值裡、屬於台灣用語或 xtask 人工放行清單 TW_ALSO_USED 的詞）".to_string(),
                format!("來源：{tw_url}"),
                format!("授權：{APACHE}"),
            ],
            &mainland,
        ),
        (
            "simplified-chars.txt",
            vec![
                "簡體專用字：擷取自 OpenCC STCharacters.txt 的鍵，已修改（排除出現在 STCharacters.txt 或 TWVariants.txt 值裡的字）"
                    .to_string(),
                format!(
                    "已扣除台灣常用異體字：{}",
                    TW_COMMON_VARIANTS.iter().collect::<String>()
                ),
                format!("來源：{st_url} {variants_url}"),
                format!("授權：{APACHE}"),
            ],
            &simplified,
        ),
    ];
    for (name, mut header, items) in outputs {
        header.push(format!("抓取日期：{date}"));
        header.push(generated.to_string());
        write(&dir.join(name), &words_file(&header, items))?;
        println!("✓ data/words/{name}：{} 筆", items.len());
    }

    println!("\n防污染檢查（請人工確認）：");
    println!("- tw-phrases 含簡體字而排除：{dropped:?}");
    println!(
        "- tw-companies 落在拒收清單或含簡體字（保留）：{:?}",
        suspicious(&companies, &mainland, &simplified)
    );
    Ok(())
}

fn curl(url: &str) -> Result<String> {
    output(Command::new("curl").args(["-fsSL", url]))
}

fn opencc_url(file: &str) -> String {
    format!(
        "https://raw.githubusercontent.com/BYVoid/OpenCC/{OPENCC_COMMIT}/data/dictionary/{file}"
    )
}

/// 一行一筆，檔頭每行加 `# `。
fn words_file(header: &[String], items: &BTreeSet<String>) -> String {
    let mut text = String::new();
    for line in header {
        text += &format!("# {line}\n");
    }
    for item in items {
        text += &format!("{item}\n");
    }
    text
}

/// 取出 JSON 裡所有 `"key": "字串"` 的值。OpenAPI 回傳的是扁平物件陣列，不需要完整的 JSON 解析器。
fn json_string_field(json: &str, key: &str) -> Result<Vec<String>> {
    let needle = format!("\"{key}\"");
    let mut values = Vec::new();
    let mut rest = json;
    while let Some(at) = rest.find(&needle) {
        rest = rest[at + needle.len()..].trim_start();
        let Some(after_colon) = rest.strip_prefix(':') else {
            continue;
        };
        let Some(body) = after_colon.trim_start().strip_prefix('"') else {
            continue;
        };
        let mut value = String::new();
        let mut chars = body.char_indices();
        let end = loop {
            match chars.next() {
                None => return Err(format!("JSON 字串沒有結尾：{key}")),
                Some((i, '"')) => break i,
                Some((_, '\\')) => match chars.next().map(|(_, c)| c) {
                    Some('n') => value.push('\n'),
                    Some('t') => value.push('\t'),
                    Some('r') => value.push('\r'),
                    Some('b') => value.push('\u{8}'),
                    Some('f') => value.push('\u{c}'),
                    Some('u') => {
                        let hex: String = chars.by_ref().take(4).map(|(_, c)| c).collect();
                        let code = u32::from_str_radix(&hex, 16)
                            .map_err(|_| format!("JSON 的 \\u 跳脫錯誤：{hex}"))?;
                        // 非 BMP 字以 surrogate pair 表示，後半段是緊接的另一個 \uXXXX。
                        let code = if (0xD800..0xDC00).contains(&code) {
                            let low: String = chars.by_ref().take(6).map(|(_, c)| c).collect();
                            let low = low
                                .strip_prefix("\\u")
                                .and_then(|h| u32::from_str_radix(h, 16).ok())
                                .ok_or("JSON 的 surrogate pair 不完整")?;
                            0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00)
                        } else {
                            code
                        };
                        value.push(char::from_u32(code).ok_or("JSON 的 \\u 跳脫不是合法字元")?);
                    }
                    Some(c) => value.push(c),
                    None => return Err(format!("JSON 字串沒有結尾：{key}")),
                },
                Some((_, c)) => value.push(c),
            }
        };
        values.push(value);
        rest = &body[end + 1..];
    }
    if values.is_empty() {
        return Err(format!("JSON 裡找不到欄位 {key}"));
    }
    Ok(values)
}

/// 只取開頭連續的漢字，去掉市場標記（中租-KY、世紀*、倚天酷碁-創、大鵬科CLMX）；
/// 剩不到 2 字的（純英數簡稱、F-再生）對輸入法沒用，略過。
fn company_names(names: Vec<String>) -> BTreeSet<String> {
    names
        .iter()
        .map(|n| {
            n.trim()
                .chars()
                .take_while(|&c| is_han(c))
                .collect::<String>()
        })
        .filter(|n| n.chars().count() >= 2)
        .collect()
}

fn is_han(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{20000}'..='\u{3FFFF}')
}

/// OpenCC 字典檔：`鍵<TAB>值 [值…]`，略過註解與空行。
fn opencc_entries(text: &str) -> Vec<(&str, Vec<&str>)> {
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let (key, values) = l.split_once('\t')?;
            Some((key.trim(), values.split_whitespace().collect()))
        })
        .collect()
}

/// TWPhrases 每行的第一個值是台灣用語；鍵等於值的保護性自對應（大數據）也一樣收。
fn tw_phrases(entries: &[(&str, Vec<&str>)]) -> BTreeSet<String> {
    entries
        .iter()
        .filter_map(|(_, values)| values.first().map(|v| v.to_string()))
        .collect()
}

/// TWPhrases 的鍵是大陸用語。鍵若也列在該行的值裡（消息、打開、信號），表示台灣也用，不拒收；
/// 屬於台灣用語或人工放行清單（`TW_ALSO_USED`）的同樣不拒收。
fn mainland_terms(entries: &[(&str, Vec<&str>)], phrases: &BTreeSet<String>) -> BTreeSet<String> {
    entries
        .iter()
        .filter(|(key, values)| {
            !values.contains(key) && !phrases.contains(*key) && !TW_ALSO_USED.contains(key)
        })
        .map(|(key, _)| key.to_string())
        .collect()
}

/// STCharacters 的鍵是簡體、值是繁體；鍵不曾出現在任何一行的值裡，才是簡體專用字。
/// OpenCC 的繁體是舊字形（群→羣、床→牀），台灣標準字形要另外從 TWVariants 的值補進繁體集合；
/// 台灣常用的異體字（`TW_COMMON_VARIANTS`）也扣除。
fn simplified_chars(
    st: &[(&str, Vec<&str>)],
    tw_variants: &[(&str, Vec<&str>)],
) -> BTreeSet<String> {
    let traditional: BTreeSet<&str> = st
        .iter()
        .chain(tw_variants)
        .flat_map(|(_, v)| v.iter().copied())
        .collect();
    st.iter()
        .map(|(key, _)| *key)
        .filter(|key| !traditional.contains(key))
        .filter(|key| !key.chars().all(|c| TW_COMMON_VARIANTS.contains(&c)))
        .map(str::to_string)
        .collect()
}

fn has_any_char(word: &str, chars: &BTreeSet<String>) -> bool {
    word.chars()
        .any(|c| chars.contains(c.encode_utf8(&mut [0; 4]) as &str))
}

/// 落在拒收清單或含簡體字的詞。
fn suspicious<'a>(
    words: &'a BTreeSet<String>,
    mainland: &BTreeSet<String>,
    simplified: &BTreeSet<String>,
) -> Vec<&'a str> {
    words
        .iter()
        .filter(|w| mainland.contains(*w) || has_any_char(w, simplified))
        .map(String::as_str)
        .collect()
}

// ---------------------------------------------------------------- helpers

/// 簡單的參數解析：旗標、`-m <值>` 與一個位置參數；結束時拒絕未使用的參數。
struct Opts {
    args: Vec<Option<String>>,
}

impl Opts {
    fn parse(args: &[String]) -> Self {
        Self {
            args: args.iter().cloned().map(Some).collect(),
        }
    }

    fn flag(&mut self, name: &str) -> bool {
        let found = self.args.iter_mut().find(|a| a.as_deref() == Some(name));
        found.map(|a| a.take()).is_some()
    }

    fn value(&mut self, name: &str) -> Result<Option<String>> {
        let Some(i) = self.args.iter().position(|a| a.as_deref() == Some(name)) else {
            return Ok(None);
        };
        self.args[i] = None;
        match self.args.get_mut(i + 1).and_then(Option::take) {
            Some(v) => Ok(Some(v)),
            None => Err(format!("{name} 需要一個值")),
        }
    }

    fn positional(&mut self) -> Option<String> {
        let slot = self
            .args
            .iter_mut()
            .find(|a| a.as_deref().is_some_and(|s| !s.starts_with('-')))?;
        slot.take()
    }

    fn finish(&self) -> Result {
        let rest: Vec<String> = self.args.iter().flatten().cloned().collect();
        if rest.is_empty() {
            Ok(())
        } else {
            Err(format!("無法辨識的參數：{}", rest.join(" ")))
        }
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn build_dir() -> PathBuf {
    root().join("build")
}

fn app_path() -> PathBuf {
    build_dir().join(format!("{APP_NAME}.app"))
}

/// cargo 把相對的 `CARGO_TARGET_DIR` 當成相對於執行目錄；xtask 一律在專案根目錄執行 cargo。
fn target_dir() -> PathBuf {
    match env::var_os("CARGO_TARGET_DIR").map(PathBuf::from) {
        Some(dir) if dir.is_absolute() => dir,
        Some(dir) => root().join(dir),
        None => root().join("target"),
    }
}

fn cargo_cmd() -> Command {
    let mut cmd = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    // 與 Info.plist 的 LSMinimumSystemVersion 一致，staticlib 才能和 swiftc 的輸出連結。
    cmd.current_dir(root())
        .env("MACOSX_DEPLOYMENT_TARGET", DEPLOYMENT_TARGET);
    cmd
}

fn profile(debug: bool) -> &'static str {
    if debug { "debug" } else { "release" }
}

/// swiftc `-target` 與 pkg 的 hostArchitectures 用的架構名稱。
fn swift_arch() -> &'static str {
    match env::consts::ARCH {
        "aarch64" => "arm64",
        other => other,
    }
}

/// pkg 檔名用的架構名稱。
fn arch() -> &'static str {
    match env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        other => other,
    }
}

fn files_with_ext(dir: &Path, ext: &str) -> Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| format!("無法讀取 {}：{e}", dir.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == ext))
        .collect();
    files.sort();
    if files.is_empty() {
        return Err(format!("{} 沒有 .{ext} 檔", dir.display()));
    }
    Ok(files)
}

fn confirm(question: &str, default: bool) -> Result<bool> {
    if !io::stdin().is_terminal() {
        return Ok(default);
    }
    print!("{question} {} ", if default { "[Y/n]" } else { "[y/N]" });
    io::stdout().flush().ok();
    let mut answer = String::new();
    io::stdin()
        .read_line(&mut answer)
        .map_err(|e| e.to_string())?;
    Ok(match answer.trim().to_lowercase().as_str() {
        "" => default,
        a => a == "y" || a == "yes",
    })
}

fn run(cmd: &mut Command) -> Result {
    println!("$ {}", describe(cmd));
    let status = cmd
        .status()
        .map_err(|e| format!("無法執行 {}：{e}", describe(cmd)))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("指令失敗（{status}）：{}", describe(cmd)))
    }
}

fn output(cmd: &mut Command) -> Result<String> {
    let out = cmd
        .output()
        .map_err(|e| format!("無法執行 {}：{e}", describe(cmd)))?;
    if !out.status.success() {
        return Err(format!(
            "指令失敗：{}\n{}",
            describe(cmd),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn git_cmd(args: &[&str]) -> Command {
    let mut cmd = Command::new("git");
    cmd.args(args).current_dir(root());
    cmd
}

fn git(args: &[&str]) -> Result {
    run(&mut git_cmd(args))
}

fn git_out(args: &[&str]) -> Result<String> {
    output(&mut git_cmd(args))
}

fn git_ok(args: &[&str]) -> bool {
    git_cmd(args).output().is_ok_and(|o| o.status.success())
}

fn describe(cmd: &Command) -> String {
    let mut parts = vec![cmd.get_program().to_string_lossy().into_owned()];
    parts.extend(cmd.get_args().map(|a| {
        let a = a.to_string_lossy();
        if a.contains(' ') {
            format!("'{a}'")
        } else {
            a.into_owned()
        }
    }));
    parts.join(" ")
}

fn read(path: &Path) -> Result<String> {
    fs::read_to_string(path).map_err(|e| format!("無法讀取 {}：{e}", path.display()))
}

fn write(path: &Path, text: &str) -> Result {
    fs::write(path, text).map_err(|e| format!("無法寫入 {}：{e}", path.display()))
}

fn copy(from: &Path, to: &Path) -> Result {
    fs::copy(from, to)
        .map(|_| ())
        .map_err(|e| format!("無法複製 {} → {}：{e}", from.display(), to.display()))
}

fn create_dir(path: &Path) -> Result {
    fs::create_dir_all(path).map_err(|e| format!("無法建立 {}：{e}", path.display()))
}

fn remove_if_exists(path: &Path) -> Result {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return Ok(());
    };
    let result = if meta.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    result.map_err(|e| format!("無法刪除 {}：{e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    fn log(subjects: &[&str], breaking: bool) -> CommitLog {
        CommitLog {
            tag: None,
            subjects: subjects.iter().map(|s| s.to_string()).collect(),
            breaking,
        }
    }

    #[test]
    fn clean_refuses_unsafe_paths() {
        let root = Path::new("/Users/me/proj");
        assert!(is_removable(Path::new("/Users/me/proj/target"), root));
        assert!(!is_removable(Path::new("/"), root));
        assert!(!is_removable(Path::new("/Users"), root));
        assert!(!is_removable(Path::new("/Users/me"), root));
        assert!(!is_removable(root, root));
        assert!(!is_removable(Path::new("relative"), root));
    }

    #[test]
    fn finds_hiime_keychain_services() {
        let dump = "keychain: \"/k\"\nversion: 512\nclass: \"genp\"\nattributes:\n    \"acct\"<blob>=\"hiime\"\n    \"svce\"<blob>=\"HiIme Claude\"\n\
keychain: \"/k\"\nclass: \"genp\"\nattributes:\n    \"acct\"<blob>=\"someone\"\n    \"svce\"<blob>=\"Other\"\n\
keychain: \"/k\"\nclass: \"inet\"\nattributes:\n    \"acct\"<blob>=\"hiime\"\n    \"svce\"<blob>=\"Web\"\n\
keychain: \"/k\"\nclass: \"genp\"\nattributes:\n    \"acct\"<blob>=\"hiime\"\n    \"svce\"<blob>=0x4869496D6520E5B7A5E4BD9C  \"HiIme \\345\\267\\245\\344\\275\\234\"\n\
keychain: \"/k\"\nclass: \"genp\"\nattributes:\n    \"acct\"<blob>=\"hiime\"\n    \"svce\"<blob>=\"HiIme Claude\"\n";
        assert_eq!(keychain_services(dump), ["HiIme Claude", "HiIme 工作"]);
        assert_eq!(parse_blob("<NULL>"), None);
    }

    #[test]
    fn picks_apple_development_identity() {
        let listing = "  1) 0CDAEC741E96E7EA6B07E9765FA7831FA7D5805A \"Apple Development: a@b.c (U86DPM475P)\"\n     1 valid identities found";
        assert_eq!(
            pick_identity(listing).as_deref(),
            Some("0CDAEC741E96E7EA6B07E9765FA7831FA7D5805A")
        );
        assert_eq!(pick_identity("     0 valid identities found"), None);
        let other = "  1) 0CDAEC741E96E7EA6B07E9765FA7831FA7D5805A \"Developer ID Application: X\"";
        assert_eq!(pick_identity(other), None);
    }

    #[test]
    fn parses_and_bumps() {
        assert_eq!(v("0.2.0").bump(Bump::Patch).to_string(), "0.2.1");
        assert_eq!(v("0.2.3").bump(Bump::Minor).to_string(), "0.3.0");
        assert_eq!(v("1.2.3").bump(Bump::Major).to_string(), "2.0.0");
        assert!(v("0.10.0") > v("0.9.9"));
        assert!(Version::parse("1.2").is_err());
        assert!(Version::parse("1.2.x").is_err());
    }

    #[test]
    fn detects_breaking_subjects() {
        assert!(is_breaking("feat!: drop macOS 12"));
        assert!(is_breaking("refactor(ui)!: new layout"));
        assert!(!is_breaking("fix: handle ! in path"));
        assert!(!is_breaking("docs: wow! great: stuff"));
    }

    #[test]
    fn suggests_bump() {
        assert!(matches!(
            suggest(&v("0.2.0"), &log(&["fix: a"], false)).0,
            Bump::Patch
        ));
        assert!(matches!(
            suggest(&v("0.2.0"), &log(&["feat: a"], false)).0,
            Bump::Minor
        ));
        assert!(matches!(
            suggest(&v("0.2.0"), &log(&["fix!: a"], true)).0,
            Bump::Minor
        ));
        assert!(matches!(
            suggest(&v("1.2.0"), &log(&["fix!: a"], true)).0,
            Bump::Major
        ));
    }

    #[test]
    fn bumps_only_workspace_package_version() {
        let text = "[workspace]\nmembers = []\n\n[workspace.package]\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace.dependencies]\nfoo = { version = \"0.1.0\" }\n";
        let out = bump_cargo_toml(text, &v("0.2.0")).unwrap();
        assert!(out.contains("[workspace.package]\nversion = \"0.2.0\"\n"));
        assert!(out.contains("foo = { version = \"0.1.0\" }"));
        assert!(bump_cargo_toml("[package]\nversion = \"0.1.0\"\n", &v("0.2.0")).is_err());
    }

    #[test]
    fn bumps_cargo_lock_entry() {
        let lock = "[[package]]\nname = \"heck\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"hiime-core\"\nversion = \"0.1.0\"\n";
        let out = bump_cargo_lock(lock, "hiime-core", &v("0.1.1")).unwrap();
        assert!(out.ends_with("name = \"hiime-core\"\nversion = \"0.1.1\"\n"));
        assert!(out.contains("name = \"heck\"\nversion = \"0.1.0\""));
        assert!(bump_cargo_lock(lock, "missing", &v("0.1.1")).is_err());
    }

    #[test]
    fn reads_and_sets_plist_strings() {
        let plist = "<dict>\n\t<key>CFBundleShortVersionString</key>\n\t<string>0.1.0</string>\n\t<key>CFBundleVersion</key>\n\t<string>1</string>\n\t<key>LSBackgroundOnly</key>\n\t<true/>\n</dict>";
        assert_eq!(
            plist_string(plist, "CFBundleShortVersionString").unwrap(),
            "0.1.0"
        );
        let out = set_plist_string(plist, "CFBundleVersion", "0.2.0").unwrap();
        assert!(out.contains("<key>CFBundleVersion</key>\n\t<string>0.2.0</string>"));
        assert!(out.contains("<string>0.1.0</string>"));
        assert!(plist_string(plist, "Missing").is_err());
        assert!(plist_string(plist, "LSBackgroundOnly").is_err());
    }

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn json_string_field_reads_values_and_escapes() {
        let json = r#"[
{"公司代號":"1101","公司簡稱":"台泥","x":"y"},
{"公司簡稱" : "A\"B\\\u53f0\ud842\udfb7"},
{"公司名稱":"公司簡稱","公司簡稱":"亞泥"}
]"#;
        assert_eq!(
            json_string_field(json, "公司簡稱").unwrap(),
            ["台泥", "A\"B\\台𠮷", "亞泥"]
        );
        assert!(json_string_field(json, "沒有").is_err());
    }

    #[test]
    fn company_names_keep_leading_han_only() {
        let names = [
            " 台泥 ",
            "亞泥",
            "台泥",
            "",
            "TSMC",
            "F-再生",
            "中租-KY",
            "世紀*",
            "倚天酷碁-創",
            "大鵬科CLMX",
            "宏-KY",
        ];
        let names = names.iter().map(|s| s.to_string()).collect();
        assert_eq!(
            company_names(names),
            set(&["中租", "世紀", "亞泥", "倚天酷碁", "台泥", "大鵬科"])
        );
    }

    #[test]
    fn mainland_terms_skip_manually_released_words() {
        let entries = opencc_entries("設備\t裝置\n信息\t資訊\n短信\t簡訊\n");
        assert_eq!(
            mainland_terms(&entries, &BTreeSet::new()),
            set(&["信息", "短信"])
        );
    }

    #[test]
    fn opencc_phrases_split_into_taiwan_and_mainland() {
        let text =
            "# header\n\n短信\t簡訊\n大數據\t大數據\n消息\t訊息 消息\n字段\t欄位\n簡訊\t訊息\n";
        let entries = opencc_entries(text);
        let phrases = tw_phrases(&entries);
        assert_eq!(phrases, set(&["大數據", "欄位", "簡訊", "訊息"]));
        // 大數據、消息列在自己那行的值裡；簡訊是另一行的台灣用語：都不拒收。
        assert_eq!(mainland_terms(&entries, &phrases), set(&["字段", "短信"]));
    }

    #[test]
    fn simplified_chars_are_keys_never_used_as_values() {
        let st = opencc_entries("软\t軟\n干\t幹 乾 干\n发\t發 髮\n台\t臺 檯 台 颱\n群\t羣\n");
        let tw_variants = opencc_entries("羣\t群\n");
        assert_eq!(simplified_chars(&st, &tw_variants), set(&["发", "软"]));
    }

    #[test]
    fn simplified_chars_skip_common_taiwan_variants() {
        let st = opencc_entries("秘\t祕\n恒\t恆\n咤\t吒\n庄\t莊\n软\t軟\n");
        assert_eq!(simplified_chars(&st, &[]), set(&["软"]));
    }

    #[test]
    fn suspicious_words_hit_mainland_or_simplified() {
        let words = set(&["台泥", "软體", "短信", "簡訊"]);
        let hits = suspicious(&words, &set(&["短信"]), &set(&["软"]));
        assert_eq!(hits, ["短信", "软體"]);
    }

    #[test]
    fn words_file_writes_header_then_one_item_per_line() {
        let header = ["來源：x".to_string(), "授權：y".to_string()];
        assert_eq!(
            words_file(&header, &set(&["乙", "甲"])),
            "# 來源：x\n# 授權：y\n乙\n甲\n"
        );
    }
}
