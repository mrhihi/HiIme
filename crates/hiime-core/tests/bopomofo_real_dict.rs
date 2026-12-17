//! 用 repo 內的真實詞庫（data/bpmf，來自 McBopomofo）驗證注音組句。

use std::path::Path;

use hiime_core::engine::bopomofo::{BopomofoEngine, Dictionary};
use hiime_core::engine::{Engine, Key};

#[test]
fn su3cl3_composes_nihao() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/bpmf/mcbopomofo-data.txt");
    let dict = Dictionary::load(&path).expect("載入 data/bpmf/mcbopomofo-data.txt");
    let mut engine = BopomofoEngine::new(dict);
    for c in "su3cl3".chars() {
        engine.handle_key(Key::Char(c));
    }
    assert_eq!(engine.handle_key(Key::Enter).commit, "你好");
}
