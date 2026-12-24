//! 輸入法與設定 App 之間的私有本機通道。
//!
//! 設定 App 是另一個行程（輸入法沒辦法在自己的視窗裡打字），但有些事只能在輸入法行程做：
//! 學習紀錄在輸入法的記憶體裡（約 30 秒才寫檔），Keychain 項目由輸入法讀寫才不會多跳授權，
//! Apple 內建模型只在輸入法行程註冊，設定存檔後也要套用到現存的 session。
//!
//! - 輸入法啟動時以 [`start_control_server`] 在設定檔旁開 `control.sock`（Unix socket，權限 0600，
//!   只有同一個使用者能連）。每個連線一個請求、一個回應，都是一行 JSON。
//! - 設定 App 用 `remote_*` 函式送請求（阻塞，要在背景執行緒或可以等的地方呼叫）。
//! - 輸入法沒在執行（socket 不存在或連不上）時：重新載入不需要（下次啟動就會讀新設定），清除學習紀錄
//!   改成直接刪掉 `learning.bin`，其他動作回傳錯誤請使用者先切換到 HiIme。
//! - API key 只寫 `HiIme` 開頭的服務名稱，避免同使用者的其他程式藉這個通道改到別的 Keychain 項目。

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{
    HiImeError, LearnedFix, LearningStats, ProfileSettings, ProfileTest, clear_learning,
    edit_learned_fix, learned_fixes, learning_stats, remove_learned_fix, test_profile,
};

/// 一般請求等回應的上限；測試 profile 另計（見 [`TEST_TIMEOUT`]）。
const TIMEOUT: Duration = Duration::from_secs(10);
/// 測試 profile 最多等 60 秒，再多留一點傳輸時間。
const TEST_TIMEOUT: Duration = Duration::from_secs(70);
/// 可以透過通道寫入的 Keychain 服務名稱前綴（設定 App 用「HiIme <profile 名稱>」）。
const KEY_SERVICE_PREFIX: &str = "HiIme";

const NOT_RUNNING: &str = "HiIme 輸入法沒有在執行：請先切換到 HiIme 輸入法（打一個字），再試一次。";

/// 輸入法外殼實作：通道上只有外殼能做的事（在通道的執行緒上呼叫，實作要自己轉回主執行緒）。
#[uniffi::export(with_foreign)]
pub trait ControlHandler: Send + Sync {
    /// 設定存檔後套用到現存的 session；回傳要顯示的錯誤，沒有則為 `None`。
    fn reload(&self) -> Option<String>;
    /// 學習紀錄已清除：丟掉各 session 進行中的回合並收起清單。
    fn learning_cleared(&self);
    /// 把 API key 寫進 Keychain（帳號 `hiime`）；回傳錯誤訊息，成功則為 `None`。
    fn save_api_key(&self, service: String, key: String) -> Option<String>;
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum Request {
    Reload,
    ClearLearning,
    LearningStats,
    LearnedFixes,
    RemoveLearnedFix {
        from: String,
        to: String,
    },
    EditLearnedFix {
        from: String,
        to: String,
        new_from: String,
        new_to: String,
    },
    SaveApiKey {
        service: String,
        key: String,
    },
    TestProfile {
        profile: ProfileSettings,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reply {
    Done,
    Reloaded(Option<String>),
    Stats(LearningStats),
    Fixes(Vec<LearnedFix>),
    Test(ProfileTest),
    Error(String),
}

/// 設定檔旁的 socket 路徑。
fn socket_path(config_path: &str) -> PathBuf {
    Path::new(config_path)
        .parent()
        .unwrap_or(Path::new(""))
        .join("control.sock")
}

/// 輸入法啟動時呼叫一次：開 socket，在背景執行緒接受連線。舊的 socket 檔（上次沒清掉）先刪掉。
#[uniffi::export]
pub fn start_control_server(
    config_path: String,
    handler: Arc<dyn ControlHandler>,
) -> Result<(), HiImeError> {
    let path = socket_path(&config_path);
    let err = |e: std::io::Error| {
        HiImeError::Settings(format!("無法建立設定通道 {}：{e}", path.display()))
    };
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(err)?;
    }
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).map_err(err)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).map_err(err)?;
    std::thread::Builder::new()
        .name("hiime-control".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let handler = handler.clone();
                let config_path = config_path.clone();
                // 測試 profile 會等很久，每個連線一條執行緒，不擋住其他請求。
                let _ = std::thread::Builder::new()
                    .name("hiime-control-conn".into())
                    .spawn(move || serve(stream, &config_path, handler.as_ref()));
            }
        })
        .map_err(err)?;
    Ok(())
}

fn serve(stream: UnixStream, config_path: &str, handler: &dyn ControlHandler) {
    let _ = stream.set_read_timeout(Some(TIMEOUT));
    let mut line = String::new();
    if BufReader::new(&stream).read_line(&mut line).is_err() {
        return;
    }
    let reply = match serde_json::from_str::<Request>(&line) {
        Ok(req) => handle(req, config_path, handler),
        Err(e) => Reply::Error(format!("看不懂的請求：{e}")),
    };
    if let Ok(mut out) = serde_json::to_string(&reply) {
        out.push('\n');
        let mut stream = stream;
        let _ = stream.write_all(out.as_bytes());
    }
}

fn handle(req: Request, config_path: &str, handler: &dyn ControlHandler) -> Reply {
    match req {
        Request::Reload => Reply::Reloaded(handler.reload()),
        Request::ClearLearning => match clear_learning(config_path.to_string()) {
            Ok(()) => {
                handler.learning_cleared();
                Reply::Done
            }
            Err(e) => Reply::Error(e.to_string()),
        },
        Request::LearningStats => Reply::Stats(learning_stats(config_path.to_string())),
        Request::LearnedFixes => Reply::Fixes(learned_fixes(config_path.to_string())),
        Request::RemoveLearnedFix { from, to } => {
            match remove_learned_fix(config_path.to_string(), from, to) {
                Ok(()) => Reply::Done,
                Err(e) => Reply::Error(e.to_string()),
            }
        }
        Request::EditLearnedFix {
            from,
            to,
            new_from,
            new_to,
        } => match edit_learned_fix(config_path.to_string(), from, to, new_from, new_to) {
            Ok(()) => Reply::Done,
            Err(e) => Reply::Error(e.to_string()),
        },
        Request::SaveApiKey { service, key } => {
            if !service.starts_with(KEY_SERVICE_PREFIX) {
                return Reply::Error(format!("不接受的 Keychain 服務名稱：{service}"));
            }
            match handler.save_api_key(service, key) {
                None => Reply::Done,
                Some(e) => Reply::Error(e),
            }
        }
        Request::TestProfile { profile } => match test_profile(profile) {
            Ok(r) => Reply::Test(r),
            Err(e) => Reply::Error(e.to_string()),
        },
    }
}

/// 送一個請求並等回應；連不上（輸入法沒在執行）時回傳 `Ok(None)`。
fn send(config_path: &str, req: &Request, timeout: Duration) -> Result<Option<Reply>, HiImeError> {
    let path = socket_path(config_path);
    let Ok(mut stream) = UnixStream::connect(&path) else {
        return Ok(None);
    };
    let err = |e: String| HiImeError::Settings(format!("和 HiIme 輸入法溝通失敗：{e}"));
    stream
        .set_read_timeout(Some(timeout))
        .and_then(|_| stream.set_write_timeout(Some(TIMEOUT)))
        .map_err(|e| err(e.to_string()))?;
    let mut line = serde_json::to_string(req).map_err(|e| err(e.to_string()))?;
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .map_err(|e| err(e.to_string()))?;
    let mut reply = String::new();
    BufReader::new(&stream)
        .read_line(&mut reply)
        .map_err(|e| err(e.to_string()))?;
    match serde_json::from_str::<Reply>(&reply) {
        Ok(Reply::Error(e)) => Err(HiImeError::Settings(e)),
        Ok(r) => Ok(Some(r)),
        Err(e) => Err(err(format!("看不懂的回應：{e}"))),
    }
}

fn unexpected() -> HiImeError {
    HiImeError::Settings("HiIme 輸入法回了不對的回應；請重新登入或重新安裝後再試。".into())
}

/// 設定存檔後請輸入法套用；回傳套用時的錯誤。輸入法沒在執行時不需要套用，回傳 `None`。
#[uniffi::export]
pub fn remote_reload(config_path: String) -> Result<Option<String>, HiImeError> {
    match send(&config_path, &Request::Reload, TIMEOUT)? {
        None => Ok(None),
        Some(Reply::Reloaded(e)) => Ok(e),
        Some(_) => Err(unexpected()),
    }
}

/// 請輸入法清除學習紀錄；輸入法沒在執行時直接刪掉 `learning.bin`（沒有記憶體中的紀錄會寫回）。
#[uniffi::export]
pub fn remote_clear_learning(config_path: String) -> Result<(), HiImeError> {
    match send(&config_path, &Request::ClearLearning, TIMEOUT)? {
        Some(Reply::Done) => Ok(()),
        Some(_) => Err(unexpected()),
        None => {
            let file = Path::new(&config_path)
                .parent()
                .unwrap_or(Path::new(""))
                .join("learning.bin");
            match std::fs::remove_file(&file) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(HiImeError::Settings(format!("無法清除學習紀錄：{e}"))),
            }
        }
    }
}

/// 向輸入法取學習統計；輸入法沒在執行時回傳 `None`（設定 App 顯示說明）。
#[uniffi::export]
pub fn remote_learning_stats(config_path: String) -> Result<Option<LearningStats>, HiImeError> {
    match send(&config_path, &Request::LearningStats, TIMEOUT)? {
        None => Ok(None),
        Some(Reply::Stats(s)) => Ok(Some(s)),
        Some(_) => Err(unexpected()),
    }
}

/// 向輸入法取學到的常修正錯字；輸入法沒在執行時回傳 `None`。
#[uniffi::export]
pub fn remote_learned_fixes(config_path: String) -> Result<Option<Vec<LearnedFix>>, HiImeError> {
    match send(&config_path, &Request::LearnedFixes, TIMEOUT)? {
        None => Ok(None),
        Some(Reply::Fixes(f)) => Ok(Some(f)),
        Some(_) => Err(unexpected()),
    }
}

/// 請輸入法刪掉一個學到的常修正錯字，立即生效。
#[uniffi::export]
pub fn remote_remove_learned_fix(
    config_path: String,
    from: String,
    to: String,
) -> Result<(), HiImeError> {
    match send(
        &config_path,
        &Request::RemoveLearnedFix { from, to },
        TIMEOUT,
    )? {
        None => Err(HiImeError::Settings(NOT_RUNNING.into())),
        Some(Reply::Done) => Ok(()),
        Some(_) => Err(unexpected()),
    }
}

/// 請輸入法改寫一個學到的詞組，立即生效。
#[uniffi::export]
pub fn remote_edit_learned_fix(
    config_path: String,
    from: String,
    to: String,
    new_from: String,
    new_to: String,
) -> Result<(), HiImeError> {
    let request = Request::EditLearnedFix {
        from,
        to,
        new_from,
        new_to,
    };
    match send(&config_path, &request, TIMEOUT)? {
        None => Err(HiImeError::Settings(NOT_RUNNING.into())),
        Some(Reply::Done) => Ok(()),
        Some(_) => Err(unexpected()),
    }
}

/// 請輸入法把 API key 寫進 Keychain。
#[uniffi::export]
pub fn remote_save_api_key(
    config_path: String,
    service: String,
    key: String,
) -> Result<(), HiImeError> {
    match send(&config_path, &Request::SaveApiKey { service, key }, TIMEOUT)? {
        None => Err(HiImeError::Settings(NOT_RUNNING.into())),
        Some(Reply::Done) => Ok(()),
        Some(_) => Err(unexpected()),
    }
}

/// 請輸入法用這個 profile 送一次範例請求（見 [`test_profile`]），最多等約 70 秒，要在背景執行緒呼叫。
#[uniffi::export]
pub fn remote_test_profile(
    config_path: String,
    profile: ProfileSettings,
) -> Result<ProfileTest, HiImeError> {
    match send(
        &config_path,
        &Request::TestProfile { profile },
        TEST_TIMEOUT,
    )? {
        None => Err(HiImeError::Settings(NOT_RUNNING.into())),
        Some(Reply::Test(r)) => Ok(r),
        Some(_) => Err(unexpected()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Fake {
        calls: Mutex<Vec<String>>,
    }

    impl ControlHandler for Fake {
        fn reload(&self) -> Option<String> {
            self.calls.lock().unwrap().push("reload".into());
            Some("壞掉了".into())
        }
        fn learning_cleared(&self) {
            self.calls.lock().unwrap().push("cleared".into());
        }
        fn save_api_key(&self, service: String, key: String) -> Option<String> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("key {service} {key}"));
            None
        }
    }

    fn temp_config(test: &str) -> String {
        // socket 路徑有長度上限（約 104 bytes），用短的暫存目錄。
        let dir = PathBuf::from("/tmp").join(format!("hiime-ctl-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("config.toml").to_string_lossy().into_owned()
    }

    #[test]
    fn requests_reach_the_input_method() {
        let config = temp_config("serve");
        let fake = Arc::new(Fake::default());
        start_control_server(config.clone(), fake.clone()).unwrap();
        let mode = std::fs::metadata(socket_path(&config))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "只有自己能連");
        assert_eq!(
            remote_reload(config.clone()).unwrap(),
            Some("壞掉了".into())
        );
        remote_save_api_key(config.clone(), "HiIme Claude".into(), "sk-1".into()).unwrap();
        let bad = remote_save_api_key(config.clone(), "Other".into(), "x".into());
        assert!(bad.is_err(), "只接受 HiIme 開頭的服務名稱");
        remote_clear_learning(config.clone()).unwrap();
        assert!(remote_learning_stats(config.clone()).unwrap().is_some());
        // 其他測試共用同一份學習紀錄（可能同時清除），用少見的字、記完馬上讀。
        let phrase = hiime_core::correct::Habit {
            from: "甲鑫丙".into(),
            to: "甲焱丙".into(),
            ..Default::default()
        };
        let list = || remote_learned_fixes(config.clone()).unwrap().unwrap();
        let edit = |to: &str| {
            let (from, old) = (phrase.from.clone(), phrase.to.clone());
            remote_edit_learned_fix(config.clone(), from, old, " 乙鑫丙".into(), to.into())
        };
        assert!(edit("乙焱").unwrap_err().to_string().contains("字數"));
        let edited = (0..20).find_map(|_| {
            {
                let store = crate::learn_store(&config);
                let mut store = store.lock().unwrap();
                for _ in 0..3 {
                    store.record_fix(&phrase, true, 4_000_000_000);
                }
            }
            let before = list().into_iter().find(|f| f.from == phrase.from)?;
            edit("乙焱丙 ").unwrap();
            let all = list();
            assert!(all.iter().all(|f| f.from != phrase.from));
            Some((before, all.into_iter().find(|f| f.from == "乙鑫丙")?))
        });
        let (before, fix) = edited.expect("列出學到的修正與改寫後的");
        assert_eq!((before.to.as_str(), before.rejected), ("甲焱丙", 0));
        assert!(before.auto_ready && fix.auto_ready, "次數保留");
        remote_remove_learned_fix(config.clone(), fix.from.clone(), fix.to.clone()).unwrap();
        let left = remote_learned_fixes(config.clone()).unwrap().unwrap();
        assert!(left.iter().all(|f| f.from != fix.from));
        assert_eq!(
            *fake.calls.lock().unwrap(),
            ["reload", "key HiIme Claude sk-1", "cleared"]
        );
        std::fs::remove_dir_all(Path::new(&config).parent().unwrap()).unwrap();
    }

    #[test]
    fn without_input_method_running() {
        let config = temp_config("absent");
        assert_eq!(remote_reload(config.clone()).unwrap(), None, "不需要套用");
        assert_eq!(remote_learning_stats(config.clone()).unwrap(), None);
        assert_eq!(remote_learned_fixes(config.clone()).unwrap(), None);
        let err = remote_save_api_key(config.clone(), "HiIme X".into(), "k".into()).unwrap_err();
        assert!(err.to_string().contains("沒有在執行"), "{err}");
        // 清除學習紀錄改成刪檔。
        let bin = Path::new(&config).parent().unwrap().join("learning.bin");
        std::fs::write(&bin, b"x").unwrap();
        remote_clear_learning(config.clone()).unwrap();
        assert!(!bin.exists());
        std::fs::remove_dir_all(Path::new(&config).parent().unwrap()).unwrap();
    }
}
