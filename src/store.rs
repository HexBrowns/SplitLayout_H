//! 配置のファイル（`<データフォルダ>/Plugin/SplitLayout_H/layouts.json`）
//!
//! 下位互換の決まり（`au2-plugin-checklist`「設定ファイルの下位互換」）に従う:
//! キーは省略でき、知らないキーは無視する。一時ファイルに書いてから置き換える。
//! 読めなかったら `.broken` へ退避し、その起動の間は上書きしない（退避できなかったときも同じ）。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::model::Node;

pub const VERSION: u32 = 1;

/// 配置の履歴の件数の上限
pub const HISTORY_MAX: usize = 5;

/// 配置の履歴の項目に付ける操作の名前。その配置が何の前のものかを表す（保存済みの古い名前はそのまま出す）
pub const OP_SWITCH: &str = "切り替え前";
pub const OP_CLOSE_FLOAT: &str = "別窓を閉じる前";
pub const OP_RESTORE: &str = "戻す前";
/// 0.6.0 以前のファイルの `previous` だけから作る項目の名前（どの操作かは残っていない）
pub const OP_UNKNOWN: &str = "直前の配置";

/// タブを外す操作の名前に入れる、タブの表示名の長さの上限（文字数）
const REMOVE_TAB_NAME_CHARS: usize = 20;

/// タブを外す操作の名前「「X」を外す前」。X はタブの表示名で、長いときは上限までにして「…」を付ける
pub fn op_remove_tab(label: &str) -> String {
    let mut name: String = label.chars().take(REMOVE_TAB_NAME_CHARS).collect();
    if label.chars().count() > REMOVE_TAB_NAME_CHARS {
        name.push('…');
    }
    format!("「{name}」を外す前")
}

/// 本体の外の別窓 1 枚
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct FloatWindow {
    /// 画面座標の x, y, 幅, 高さ
    pub rect: [i32; 4],
    pub root: Node,
}

impl Default for FloatWindow {
    fn default() -> Self {
        Self { rect: [200, 200, 800, 600], root: Node::default() }
    }
}

/// 主の枠と別窓をまとめた 1 つの配置
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutSet {
    pub main: Node,
    pub windows: Vec<FloatWindow>,
}

impl LayoutSet {
    pub fn renumber(&mut self) {
        self.main.renumber();
        for w in &mut self.windows {
            w.root.renumber();
        }
    }

    pub fn titles(&self) -> Vec<String> {
        let mut t = self.main.titles();
        for w in &self.windows {
            t.extend(w.root.titles());
        }
        t
    }

    /// 内容が同じ配置か。区画の番号（保存しない値）の違いは同じとみなす
    pub fn same_content(&self, other: &LayoutSet) -> bool {
        match (serde_json::to_value(self), serde_json::to_value(other)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Named {
    pub name: String,
    pub layout: LayoutSet,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Store {
    pub version: u32,
    /// 今の配置（終了時に書き、次の起動で戻す）
    pub current: LayoutSet,
    /// 名前を付けて保存した配置。先頭の 5 つが編集メニューの「配置 1〜5」
    pub saved: Vec<Named>,
    /// 鍵ごとの、本体の分離の窓の位置（x, y, 幅, 高さ）。題の変わる窓を次の起動で見分ける（`ident`）
    pub rects: std::collections::BTreeMap<String, [i32; 4]>,
    /// プラグインの窓の中の窓の手掛かり（`host::fingerprint`）→ 鍵。言語で題が訳されても同じタブとして見分ける（`ident`。v0.3.5 で足した）
    pub fps: std::collections::BTreeMap<String, String>,
    /// 直前の配置（v0.5.0 で足した）。v0.7.0 からは `history` の先頭の写しで、0.6.0 以前が読むために書く
    pub previous: Option<LayoutSet>,
    /// 配置の履歴（新しい順、`HISTORY_MAX` 件まで。`name` は操作の名前。切り替え・別窓の ×・タブを外す操作の直前と、戻す前の配置。v0.7.0 で足した）
    pub history: Vec<Named>,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            version: VERSION,
            current: LayoutSet::default(),
            saved: Vec::new(),
            rects: Default::default(),
            fps: Default::default(),
            previous: None,
            history: Vec::new(),
        }
    }
}

impl Store {
    /// 配置を履歴の先頭に入れる。同じ内容の項目は履歴のどこにあっても消す（名前は新しい操作の名前になる）。
    /// 上限を超えた分は古い順に捨てる
    pub fn push_history(&mut self, operation: &str, layout: LayoutSet) {
        self.history.retain(|n| !n.layout.same_content(&layout));
        self.history.insert(0, Named { name: operation.to_string(), layout });
        self.history.truncate(HISTORY_MAX);
        self.sync_previous();
    }

    /// 履歴の `index` 番目を抜いて返し、今の配置（`current`）を先頭に入れる。番号が無ければ何もしないで None。
    /// 今の配置と同じ内容の項目がほかにあれば消えるので、件数が 1 減ることがある
    pub fn swap_history(&mut self, index: usize, current: LayoutSet) -> Option<Named> {
        if index >= self.history.len() {
            return None;
        }
        let picked = self.history.remove(index);
        self.push_history(OP_RESTORE, current);
        Some(picked)
    }

    /// `previous` を履歴の先頭にそろえる
    fn sync_previous(&mut self) {
        self.previous = self.history.first().map(|n| n.layout.clone());
    }

    /// 保存した配置の名前を変える。同じ名前がほかにあれば断る（理由の文）
    pub fn rename_saved(&mut self, index: usize, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("配置の名前を入力してください".into());
        }
        if self.saved.iter().enumerate().any(|(i, n)| i != index && n.name == name) {
            return Err(format!("「{name}」という名前の配置があります。別の名前を入力してください"));
        }
        match self.saved.get_mut(index) {
            Some(n) => {
                n.name = name.to_string();
                Ok(())
            }
            None => Err("名前を変える配置が見つかりません".into()),
        }
    }

    /// 保存した配置を 1 つ上か下へ移す。移せたら真
    pub fn move_saved(&mut self, index: usize, up: bool) -> bool {
        let to = if up { index.checked_sub(1) } else { index.checked_add(1) };
        match to {
            Some(to) if index < self.saved.len() && to < self.saved.len() => {
                self.saved.swap(index, to);
                true
            }
            _ => false,
        }
    }
}

pub fn path() -> PathBuf {
    aviutl2::config::app_data_path().join("Plugin").join("SplitLayout_H").join("layouts.json")
}

pub struct Loaded {
    pub store: Store,
    /// 偽ならこの起動の間は書かない（読めなかったファイルを守るため）
    pub writable: bool,
    /// ログに出す一言（読めなかったときなど）
    pub message: Option<String>,
}

pub fn load(path: &Path) -> Loaded {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Loaded { store: Store::default(), writable: true, message: None };
        }
        Err(e) => return broken(path, &format!("読めない: {e}")),
    };
    let text = match String::from_utf8(bytes) {
        Ok(t) => t,
        Err(_) => return broken(path, "UTF-8 でない"),
    };
    match serde_json::from_str::<Store>(&text) {
        Ok(mut store) => {
            store.current.renumber();
            for n in &mut store.saved {
                n.layout.renumber();
            }
            // 0.6.0 以前のファイル（`previous` だけ）は、それを履歴の 1 件目にする
            if store.history.is_empty() {
                if let Some(p) = store.previous.take() {
                    store.history.push(Named { name: OP_UNKNOWN.to_string(), layout: p });
                }
            }
            store.history.truncate(HISTORY_MAX);
            for n in &mut store.history {
                n.layout.renumber();
            }
            store.sync_previous();
            let message = (store.version > VERSION)
                .then(|| format!("新しい版（{}）の配置ファイルを読んだ。知らない項目は無視する", store.version));
            store.version = VERSION;
            Loaded { store, writable: true, message }
        }
        Err(e) => broken(path, &format!("解析できない: {e}")),
    }
}

fn broken(path: &Path, why: &str) -> Loaded {
    let backup = path.with_extension("json.broken");
    let moved = std::fs::copy(path, &backup).is_ok();
    let message = if moved {
        format!("配置ファイルが{why}。{} へ退避し、空の配置で始める", backup.display())
    } else {
        format!("配置ファイルが{why}。退避もできなかったので、この起動の間は保存しない")
    };
    Loaded { store: Store::default(), writable: moved, message: Some(message) }
}

pub fn save(path: &Path, store: &Store) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_string_pretty(store).map_err(std::io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Dock, Target};

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("split_layout_h_test_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn round_trip() {
        let dir = tmpdir("rt");
        let p = dir.join("layouts.json");
        let mut s = Store::default();
        s.current.main.insert(Target::Root, "プレビュー編集", Dock::Center);
        let id = s.current.main.first_pane_id();
        s.current.main.insert(Target::Pane(id), "レイヤー編集", Dock::Bottom);
        s.current.windows.push(FloatWindow { rect: [10, 20, 300, 400], root: Node::default() });
        s.saved.push(Named { name: "編集".into(), layout: s.current.clone() });
        save(&p, &s).unwrap();
        let l = load(&p);
        assert!(l.writable && l.message.is_none());
        assert_eq!(l.store.current.titles(), vec!["プレビュー編集", "レイヤー編集"]);
        assert_eq!(l.store.current.windows[0].rect, [10, 20, 300, 400]);
        assert_eq!(l.store.saved[0].name, "編集");
        assert!(!dir.join("layouts.json.tmp").exists());
    }

    #[test]
    fn missing_file_is_empty_and_writable() {
        let dir = tmpdir("missing");
        let l = load(&dir.join("layouts.json"));
        assert!(l.writable && l.message.is_none());
        assert!(l.store.current.main.is_empty_pane());
    }

    #[test]
    fn old_and_partial_files_load() {
        let dir = tmpdir("partial");
        let p = dir.join("layouts.json");
        // 版も別窓も保存した配置も無い、木だけのファイル。知らないキーも混ぜる
        std::fs::write(&p, r#"{"current":{"main":{"split":"v","ratio":0.6,"a":{"tabs":["A"]},"b":{"tabs":["B"],"active":1}}},"later":true}"#).unwrap();
        let l = load(&p);
        assert!(l.writable);
        assert_eq!(l.store.current.titles(), vec!["A", "B"]);
        assert!(l.store.current.windows.is_empty());
        assert_eq!(l.store.version, VERSION);
        assert!(l.store.previous.is_none(), "previous の無いファイル");
    }

    /// v0.4.0 が書いた形（previous が無い。saved・rects・fps がある）
    #[test]
    fn v040_file_without_previous_loads() {
        let dir = tmpdir("v040");
        let p = dir.join("layouts.json");
        std::fs::write(
            &p,
            r#"{"version":1,"current":{"main":{"tabs":["A","B"],"active":1},"windows":[{"rect":[1,2,300,400],"root":{"tabs":["C"],"active":0}}]},
                "saved":[{"name":"編集","layout":{"main":{"tabs":["A"],"active":0},"windows":[]}}],"rects":{"A":[0,0,10,10]},"fps":{"Static|x":"B"}}"#,
        )
        .unwrap();
        let l = load(&p);
        assert!(l.writable && l.message.is_none());
        assert!(l.store.previous.is_none() && l.store.history.is_empty());
        assert_eq!(l.store.current.titles(), vec!["A", "B", "C"]);
        assert_eq!(l.store.saved[0].name, "編集");
        assert_eq!(l.store.fps.get("Static|x").map(String::as_str), Some("B"));
    }

    /// タブ 1 枚の配置
    fn one(title: &str) -> LayoutSet {
        let mut set = LayoutSet::default();
        set.main.insert(Target::Root, title, Dock::Center);
        set
    }

    fn entries(s: &Store) -> Vec<(String, String)> {
        s.history.iter().map(|n| (n.name.clone(), n.layout.titles().join(","))).collect()
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    /// v0.5.0〜v0.6.0 が書いた形（`previous` だけで `history` が無い）
    #[test]
    fn previous_only_old_file_becomes_history() {
        let dir = tmpdir("previous_only");
        let p = dir.join("layouts.json");
        std::fs::write(&p, r#"{"version":1,"current":{"main":{"tabs":["A"]}},"previous":{"main":{"tabs":["前"],"active":0},"windows":[]}}"#).unwrap();
        let l = load(&p);
        assert!(l.writable && l.message.is_none());
        assert_eq!(entries(&l.store), pairs(&[(OP_UNKNOWN, "前")]));
        assert_eq!(l.store.previous.map(|p| p.titles()), Some(vec!["前".to_string()]));
    }

    #[test]
    fn history_round_trip_and_previous_is_head() {
        let dir = tmpdir("history");
        let p = dir.join("layouts.json");
        let mut s = Store::default();
        s.push_history(OP_SWITCH, one("古い"));
        s.push_history(OP_CLOSE_FLOAT, one("新しい"));
        save(&p, &s).unwrap();
        let l = load(&p);
        assert_eq!(entries(&l.store), pairs(&[(OP_CLOSE_FLOAT, "新しい"), (OP_SWITCH, "古い")]));
        // 0.6.0 以前は `previous` を読む。履歴の先頭が入っている
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(v["previous"]["main"]["tabs"][0], "新しい");
    }

    #[test]
    fn history_keeps_five_newest() {
        let mut s = Store::default();
        for t in ["1", "2", "3", "4", "5", "6", "7"] {
            s.push_history(OP_SWITCH, one(t));
        }
        let titles: Vec<String> = s.history.iter().map(|n| n.layout.titles().join(",")).collect();
        assert_eq!(titles, ["7", "6", "5", "4", "3"]);
    }

    #[test]
    fn history_keeps_one_entry_per_content() {
        let mut s = Store::default();
        s.push_history(OP_SWITCH, one("A"));
        let mut same = one("A");
        same.renumber();
        s.push_history(OP_RESTORE, same);
        assert_eq!(entries(&s), pairs(&[(OP_RESTORE, "A")]), "区画の番号が違っても同じ内容。名前は新しい操作");
        let mut moved = one("A");
        moved.windows.push(FloatWindow::default());
        s.push_history(OP_CLOSE_FLOAT, moved);
        assert_eq!(s.history.len(), 2, "別窓が違えば別の内容");
        s.push_history(OP_SWITCH, one("A"));
        assert_eq!(entries(&s), pairs(&[(OP_SWITCH, "A"), (OP_CLOSE_FLOAT, "A")]), "先頭でない同じ内容も消して先頭へ");
        // 2 つの配置を交互に切り替えても 2 件のまま
        let mut s = Store::default();
        for t in ["B", "C", "B", "C", "B", "C"] {
            s.push_history(OP_SWITCH, one(t));
        }
        assert_eq!(entries(&s), pairs(&[(OP_SWITCH, "C"), (OP_SWITCH, "B")]));
        assert_eq!(s.previous.as_ref().map(|p| p.titles()), Some(vec!["C".to_string()]));
    }

    /// 戻す前の配置が履歴のほかの項目と同じなら、その項目が消えて件数が 1 減る
    #[test]
    fn swap_history_drops_the_duplicate_of_current() {
        let mut s = Store::default();
        for t in ["1", "2", "3"] {
            s.push_history(OP_SWITCH, one(t));
        }
        let picked = s.swap_history(0, one("1")).unwrap();
        assert_eq!(picked.layout.titles(), ["3"]);
        assert_eq!(entries(&s), pairs(&[(OP_RESTORE, "1"), (OP_SWITCH, "2")]));
        assert_eq!(s.previous.as_ref().map(|p| p.titles()), Some(vec!["1".to_string()]));
    }

    #[test]
    fn remove_tab_name_has_the_label_shortened() {
        assert_eq!(op_remove_tab("色設定"), "「色設定」を外す前");
        let just = "あ".repeat(REMOVE_TAB_NAME_CHARS);
        assert_eq!(op_remove_tab(&just), format!("「{just}」を外す前"));
        let long = "あ".repeat(REMOVE_TAB_NAME_CHARS + 1);
        assert_eq!(op_remove_tab(&long), format!("「{just}…」を外す前"));
    }

    #[test]
    fn swap_history_takes_the_picked_and_pushes_current() {
        let mut s = Store::default();
        for t in ["1", "2", "3"] {
            s.push_history(OP_SWITCH, one(t));
        }
        assert!(s.swap_history(3, one("今")).is_none());
        assert_eq!(s.history.len(), 3);
        let picked = s.swap_history(2, one("今")).unwrap();
        assert_eq!(picked.layout.titles(), ["1"]);
        assert_eq!(entries(&s), pairs(&[(OP_RESTORE, "今"), (OP_SWITCH, "3"), (OP_SWITCH, "2")]));
        assert_eq!(s.previous.as_ref().map(|p| p.titles()), Some(vec!["今".to_string()]));
        // 先頭へ戻すのを 2 回行うと元に戻る
        let back = s.swap_history(0, picked.layout).unwrap();
        assert_eq!(back.layout.titles(), ["今"]);
        assert_eq!(s.history[0].layout.titles(), ["1"]);
        assert_eq!(s.history.len(), 3);
    }

    #[test]
    fn rename_and_move_saved() {
        let mut s = Store::default();
        for n in ["a", "b", "c"] {
            s.saved.push(Named { name: n.into(), layout: LayoutSet::default() });
        }
        let names = |s: &Store| s.saved.iter().map(|n| n.name.clone()).collect::<Vec<_>>();
        assert!(s.rename_saved(0, "b").unwrap_err().contains("「b」"), "同じ名前は断る");
        assert!(s.rename_saved(0, "  ").is_err());
        assert!(s.rename_saved(9, "z").is_err());
        assert!(s.rename_saved(0, "a").is_ok(), "同じ名前のまま");
        assert!(s.rename_saved(0, " A ").is_ok());
        assert_eq!(names(&s), ["A", "b", "c"]);
        assert!(!s.move_saved(0, true) && !s.move_saved(2, false) && !s.move_saved(7, true));
        assert!(s.move_saved(2, true));
        assert_eq!(names(&s), ["A", "c", "b"]);
        assert!(s.move_saved(0, false));
        assert_eq!(names(&s), ["c", "A", "b"]);
    }

    #[test]
    fn broken_file_is_backed_up_and_kept() {
        let dir = tmpdir("broken");
        let p = dir.join("layouts.json");
        std::fs::write(&p, "{ これは JSON ではない").unwrap();
        let l = load(&p);
        assert!(l.message.is_some());
        assert!(l.writable, "退避できたら書いてよい");
        assert!(dir.join("layouts.json.broken").exists());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{ これは JSON ではない", "元のファイルは上書きしない");
    }
}
