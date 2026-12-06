//! 全体の状態と操作
//!
//! 状態は UI スレッドの `thread_local` に 1 つ置く（本体の UI スレッドからしか触らない）。
//! **借りている間に、窓へメッセージを送る Win32 を呼ばない。** はめ込み・移動・キャプチャは、
//! 状態から「何をするか」を取り出してから、借りずに行う（返ってきたメッセージで二重に借りないため）。
//!
//! パネルは**鍵**で覚える。ふつうは窓の題で、シーンのプレビューだけは `host::SCENE_PREVIEW`
//! （題が表示中のシーン名になるので、題で覚えると別のパネルとして扱ってしまう）。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{InvalidateRect, MonitorFromRect, MONITOR_DEFAULTTONULL};
use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::drag::{self, Drop, Source};
use crate::frame::{self, FrameKind};
use crate::host::{self, h, raw, Embedded};
use crate::model::{self, Dock, Layout, Node, Target};
use crate::store::{self, FloatWindow, LayoutSet, Named, Store};

pub const WM_APP_SCAN: u32 = WM_APP + 1;
pub const WM_APP_PANEL_GONE: u32 = WM_APP + 2;
pub const WM_APP_REFRESH_PANEL: u32 = WM_APP + 3;
pub const WM_APP_FLOAT_DROP: u32 = WM_APP + 4;
pub const WM_APP_SWITCH: u32 = WM_APP + 5;
pub const WM_APP_OPEN_FLOAT: u32 = WM_APP + 6;
pub const WM_APP_FRONT: u32 = WM_APP + 7;
/// 自作のプラグインの窓を 1 つの別窓にまとめる（編集メニューから。`gather`）
pub const WM_APP_GATHER: u32 = WM_APP + 20;
/// 名前でタブを前に出す（ほかのプラグインから。lparam は `Box<String>`。`gather`）
pub const WM_APP_FRONT_KEY: u32 = WM_APP + 21;
/// 保存の失敗の帯が出る・消えるので、主の枠を並べ直す
pub const WM_APP_RELAYOUT: u32 = WM_APP + 9;
/// 直前の配置に戻す（編集メニューから）
pub const WM_APP_RESTORE: u32 = WM_APP + 10;
/// 区画の操作（編集メニューから。wparam は `PaneOp` の番号）
pub const WM_APP_PANE_OP: u32 = WM_APP + 11;
/// 本体の編集状態が変わった（イベント用のスレッドから主の枠へ）
pub const WM_APP_EDIT_STATE: u32 = WM_APP + 12;
/// 全画面の間の Esc（wparam は全画面の窓）
pub const WM_APP_FS_ESC: u32 = WM_APP + 13;
/// タブと区切りのドラッグ中に Esc を見るタイマー
pub const TIMER_DRAG: usize = 4;
pub const DRAG_POLL_MS: u32 = 30;
pub const TIMER_RESUME: usize = 1;
/// 起動から少し経っても、はめ込めずに隠したままの窓があれば出す
pub const TIMER_UNCLOAK: usize = 2;
pub const UNCLOAK_AFTER_MS: u32 = 5000;
/// 起動の後、灰色の前のタブを、窓のあるタブに譲らせる（`prefer_live_tabs`）。はめ込みが済んでから（見回りの後）にする
pub const TIMER_LIVE_TABS: usize = 3;
pub const LIVE_TABS_AFTER_MS: u32 = 3000;

/// 隠れたタブ・最大化で隠れた区画の窓を置く場所（加えて `SW_HIDE` で隠す。`host::set_shown`）
const OFFSCREEN: i32 = -32000;

/// 主の枠（編集メニューのコールバックなど、別の所からメッセージを送る先）
pub static MAIN_FRAME: AtomicIsize = AtomicIsize::new(0);

/// 読めなかった配置ファイルを退避できなかった起動の、保存しない理由
const NOT_WRITABLE: &str = "読めなかったファイルを守るため、この起動の間は保存を止めています";

/// 編集メニューの区画の操作（番号は `WM_APP_PANE_OP` の wparam）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneOp {
    NextTab = 0,
    PrevTab = 1,
    Maximize = 2,
    MoveToNextPane = 3,
}

impl PaneOp {
    pub const ALL: [PaneOp; 4] = [PaneOp::NextTab, PaneOp::PrevTab, PaneOp::Maximize, PaneOp::MoveToNextPane];

    pub fn menu_name(self) -> &'static str {
        match self {
            PaneOp::NextTab => "次のタブ",
            PaneOp::PrevTab => "前のタブ",
            PaneOp::Maximize => "この区画を広げる／戻す",
            PaneOp::MoveToNextPane => "タブを次の区画へ移す",
        }
    }
}

pub struct Frame {
    pub hwnd: isize,
    pub kind: FrameKind,
    pub root: Node,
    pub maximized: Option<u64>,
    pub layout: Layout,
    pub tabs: Vec<frame::TabBox>,
    /// 見出しのボタン（タブの ×・タブの一覧・広げる／戻す・メニュー）
    pub buttons: Vec<frame::ButtonBox>,
    /// 下端の帯の高さ（保存の失敗を知らせる間の主の枠。ほかは 0）
    pub banner: i32,
    /// 区画ごとのタブ列の送り量（画素）と、そのとき選んでいたタブの番号（収まらないときの横スクロール）
    pub tab_scroll: HashMap<u64, (i32, usize)>,
}

impl Frame {
    pub fn new(hwnd: isize, kind: FrameKind, root: Node) -> Self {
        Self {
            hwnd,
            kind,
            root,
            maximized: None,
            layout: Layout::default(),
            tabs: Vec::new(),
            buttons: Vec::new(),
            banner: 0,
            tab_scroll: Default::default(),
        }
    }
}

/// タブ列を見出しの上のホイールで送る（delta は WM_MOUSEWHEEL の値。上へ回すと左のタブが見える）
pub fn scroll_tabs(frame_hwnd: HWND, x: i32, y: i32, delta: i32) -> bool {
    let hit = with_app(|app| {
        let f = app.frame_mut(raw(frame_hwnd))?;
        let pane = f.layout.panes.iter().find(|p| p.visible && p.header.contains(x, y))?.id;
        let step = frame::metrics(frame_hwnd).header * 2;
        let e = f.tab_scroll.entry(pane).or_insert((0, 0));
        // 範囲は relayout がタブの幅の合計から決め直す
        e.0 = (e.0 - delta / 120 * step).max(0);
        Some(())
    })
    .flatten()
    .is_some();
    if hit {
        relayout(frame_hwnd);
    }
    hit
}

/// マウスの状態（枠をまたぐ操作もあるので、枠ではなく全体に持つ）
pub enum Mouse {
    None,
    /// 区切りをドラッグ中。`original` は始めたときの木（毎回ここから計算し直して誤差を溜めない）
    Splitter { frame: isize, id: u64, span: i32, original: Node },
    /// タブを押した（まだ動かしていない）
    TabPress { pane: u64, key: String, start: POINT },
    /// 見出しのボタンを押した（同じボタンの上で離すと働く）
    ButtonPress { frame: isize, button: frame::ButtonBox },
    /// タブか分離の窓をドラッグ中
    Dragging(drag::Session),
}

pub struct App {
    pub main_window: isize,
    pub store: Store,
    pub writable: bool,
    pub frames: Vec<Frame>,
    pub embedded: HashMap<isize, Embedded>,
    /// この起動の間に一度はめ込んだ窓の鍵（題が変わっても同じタブとして扱う。`ident`）
    pub seen: HashMap<isize, String>,
    pub mouse: Mouse,
    /// 本体が閉じかけている間は、はめ込まない
    pub suspended: bool,
    /// `layouts.json` の場所
    pub store_path: PathBuf,
    /// 最後の保存の失敗の理由（成功で消える。ある間は主の枠の下端に帯を出す）
    pub save_error: Option<String>,
    /// 最後に押した区画（枠, 区画）。キーの焦点がはめ込んだ窓に無いときの、区画の操作の対象
    pub last_pane: Option<(isize, u64)>,
    /// 起動の後に利用者が枠を操作した（その後はタブを自動で切り替えない）
    pub user_touched: bool,
    /// マウスを載せている区切り（枠, 分割）
    pub hover_splitter: Option<(isize, u64)>,
    /// 再生の間の全画面（`fullscreen`）
    pub fullscreen: Option<crate::fullscreen::Fullscreen>,
    /// 最後に見た編集状態が再生中
    pub playing: bool,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static SCAN_PENDING: Cell<bool> = const { Cell::new(false) };
    static FRONT_QUEUE: RefCell<Vec<(isize, usize)>> = const { RefCell::new(Vec::new()) };
    static FRONT_POSTED: Cell<bool> = const { Cell::new(false) };
}

/// 状態を借りて f を呼ぶ。借りられなければ（入れ子になった）None
pub fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| match a.try_borrow_mut() {
        Ok(mut g) => g.as_mut().map(f),
        Err(_) => {
            tracing::warn!("状態を二重に借りようとした（操作を 1 つ飛ばした）");
            None
        }
    })
}

/// 借りられなければ黙って None（本体の処理の途中から同期で呼ばれる所で使う）
pub(crate) fn try_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

pub fn install(app: App) {
    APP.with(|a| *a.borrow_mut() = Some(app));
}

pub fn take() -> Option<App> {
    APP.with(|a| a.borrow_mut().take())
}

impl App {
    pub fn new(main_window: isize, store: Store, writable: bool, store_path: PathBuf, frames: Vec<Frame>) -> Self {
        Self {
            main_window,
            store,
            writable,
            frames,
            embedded: Default::default(),
            seen: Default::default(),
            mouse: Mouse::None,
            suspended: false,
            store_path,
            save_error: (!writable).then(|| NOT_WRITABLE.to_string()),
            last_pane: None,
            user_touched: false,
            hover_splitter: None,
            fullscreen: None,
            playing: false,
        }
    }

    /// 保存の失敗を知らせる帯の文
    pub fn save_error_text(&self) -> Option<String> {
        self.save_error
            .as_ref()
            .map(|e| format!("配置を保存できません（{e}）。{} の場所と権限を確かめてください", self.store_path.display()))
    }

    /// 今の配置を配置の履歴の先頭に覚える（切り替え・別窓の ×・タブを外す操作の直前。`operation` は操作の名前）。本体が閉じる途中は覚えない
    pub fn remember_previous(&mut self, operation: &str) {
        if !self.suspended {
            let current = self.current_set();
            self.store.push_history(operation, current);
        }
    }

    pub fn frame(&self, hwnd: isize) -> Option<&Frame> {
        self.frames.iter().find(|f| f.hwnd == hwnd)
    }

    pub fn frame_mut(&mut self, hwnd: isize) -> Option<&mut Frame> {
        self.frames.iter_mut().find(|f| f.hwnd == hwnd)
    }

    /// 鍵を持つ枠
    pub fn frame_of_key(&self, key: &str) -> Option<isize> {
        self.frames.iter().find(|f| f.root.contains(key)).map(|f| f.hwnd)
    }

    pub fn embedded_by_key(&self, key: &str) -> Option<&Embedded> {
        self.embedded.values().find(|e| e.key == key)
    }

    pub fn all_keys(&self) -> Vec<String> {
        self.frames.iter().flat_map(|f| f.root.titles()).collect()
    }

    /// 鍵をどの枠の木からも取り除く
    pub fn remove_key_everywhere(&mut self, key: &str) {
        for f in &mut self.frames {
            if f.root.remove_title(key) && f.maximized.is_some_and(|m| f.root.pane(m).is_none()) {
                f.maximized = None;
            }
        }
    }

    pub fn current_set(&self) -> LayoutSet {
        let mut set = LayoutSet::default();
        for f in &self.frames {
            match f.kind {
                FrameKind::Main => set.main = f.root.clone(),
                FrameKind::Float => {
                    let mut r = RECT::default();
                    unsafe {
                        let _ = GetWindowRect(h(f.hwnd), &mut r);
                    }
                    set.windows.push(FloatWindow {
                        rect: [r.left, r.top, r.right - r.left, r.bottom - r.top],
                        root: f.root.clone(),
                    });
                }
            }
        }
        set
    }

    /// 保存する。失敗の理由は `save_error` に残る（成功で消える）
    pub fn save(&mut self) {
        self.store.current = self.current_set();
        let error = if !self.writable {
            Some(NOT_WRITABLE.to_string())
        } else {
            store::save(&self.store_path, &self.store).err().map(|e| e.to_string())
        };
        if error != self.save_error {
            if let Some(e) = &error {
                tracing::warn!("配置を保存できなかった: {e}");
            }
            self.save_error = error;
            // 帯の出し入れは後で（借りている間なので、投げるだけ）
            let f = MAIN_FRAME.load(Ordering::Acquire);
            if f != 0 {
                unsafe {
                    let _ = PostMessageW(Some(h(f)), WM_APP_RELAYOUT, WPARAM(0), LPARAM(0));
                }
            }
        }
    }
}

fn main_window() -> Option<HWND> {
    with_app(|a| a.main_window).filter(|v| *v != 0).map(h)
}

fn main_frame() -> HWND {
    h(MAIN_FRAME.load(Ordering::Acquire))
}

/// 今のプロジェクトのシーン名。本体の最初のプロジェクトの読み込みの前は読めない（`get_scene_names` が panic する）ので空
pub fn scene_names() -> Vec<String> {
    if !crate::EDIT_HANDLE.is_ready() {
        return Vec::new();
    }
    crate::EDIT_HANDLE.get_scene_names().into_iter().map(|(n, _)| n).collect()
}

/// 窓の鍵を決める（`ident::resolve`）。借りている間に呼ぶ（窓にメッセージは送らない）
fn resolve_keys(app: &App, wins: &[crate::ident::Win], scenes: &[String]) -> Vec<String> {
    let layout_keys = app.all_keys();
    let embedded_keys: std::collections::HashSet<String> = app.embedded.values().map(|e| e.key.clone()).collect();
    let known = crate::ident::Known {
        seen: &app.seen,
        scenes,
        layout_keys: &layout_keys,
        embedded_keys: &embedded_keys,
        rects: &app.store.rects,
        fps: &app.store.fps,
    };
    crate::ident::resolve(wins, &known)
}

/// はめ込んだことを覚える（鍵と、次の起動で見分けるための位置と、プラグインの窓なら中の窓の手掛かり）。
/// 手掛かりが同じ窓をほかにもはめ込んでいれば、どちらの鍵か決められないので覚えない（覚えていたものも消す）
fn remember(app: &mut App, e: &Embedded) {
    app.seen.insert(e.hwnd, e.key.clone());
    app.store.rects.insert(e.key.clone(), e.top_rect());
    if let Some(fp) = &e.fp {
        let shared = app.embedded.values().any(|o| o.hwnd != e.hwnd && o.fp.as_deref() == Some(fp.as_str()));
        if shared {
            app.store.fps.remove(fp);
        } else {
            app.store.fps.insert(fp.clone(), e.key.clone());
        }
    }
}

/// はめ込んだ窓の今の題が、別の灰色のタブとして配置に残っていれば外す（`ident::duplicate_tab`）。
/// `new` は今はめ込んだ窓。窓の題はここで読む（状態を借りる前に）。外したら真
fn drop_duplicate_tabs(new: &[isize]) -> bool {
    if new.is_empty() {
        return false;
    }
    let embedded: Vec<isize> = with_app(|app| app.embedded.keys().copied().collect()).unwrap_or_default();
    let floating: Vec<HWND> = main_window().map(host::enum_panel_windows).unwrap_or_default();
    let mut titles: Vec<(isize, String)> = embedded.iter().map(|w| (*w, host::title_of(h(*w)))).collect();
    titles.extend(floating.iter().map(|w| (raw(*w), host::title_of(*w))));
    with_app(|app| {
        let mut removed = false;
        for &w in new {
            let Some(key) = app.embedded.get(&w).map(|e| e.key.clone()) else { continue };
            let Some(title) = titles.iter().find(|(id, _)| *id == w).map(|(_, t)| t.clone()) else { continue };
            let others: Vec<String> = titles.iter().filter(|(id, _)| *id != w).map(|(_, t)| t.clone()).collect();
            let embedded_keys: std::collections::HashSet<String> = app.embedded.values().map(|e| e.key.clone()).collect();
            if let Some(dup) = crate::ident::duplicate_tab(&title, &key, &app.all_keys(), &embedded_keys, &others) {
                app.remove_key_everywhere(&dup);
                tracing::info!("「{key}」と同じ窓の灰色のタブ「{dup}」を外した（窓の題が変わって別のタブになっていた）");
                removed = true;
            }
        }
        if removed {
            app.save();
        }
        removed
    })
    .unwrap_or(false)
}

/// 起動の後に 1 回だけ: 前のタブに窓が無く（灰色）、同じ区画のほかのタブに窓があれば、そちらを前に出す。
/// 窓を見分けられなかったとき（題が変わった・本体が窓を作らなかった）に、灰色のタブが前に出たまま、
/// はめ込んだ窓が裏に回って見えなくなるのを防ぐ（2026-10-13 に本番で起きた）。起動の後に限るのは、
/// 使っている間に灰色のタブを選ぶ（灰色のタブとして窓を入れる。`ident::placeholder_to_fill`）のを妨げないため
pub fn prefer_live_tabs() {
    // 起動の後に利用者が枠を操作していたら、選んだとおりに任せる
    if with_app(|a| a.user_touched).unwrap_or(false) {
        return;
    }
    // 本体の窓がまだ出ていなければ（起動の途中）、はめ込みも済んでいないので待つ
    if !main_window().is_some_and(|m| unsafe { IsWindowVisible(m).as_bool() }) {
        unsafe {
            let _ = SetTimer(Some(main_frame()), TIMER_LIVE_TABS, LIVE_TABS_AFTER_MS, None);
        }
        return;
    }
    let changed: Vec<isize> = with_app(|app| {
        let live: std::collections::HashSet<String> = app.embedded.values().map(|e| e.key.clone()).collect();
        let mut changed = Vec::new();
        for f in &mut app.frames {
            let moves: Vec<(u64, usize, String, String)> = f
                .root
                .panes()
                .iter()
                .filter_map(|p| {
                    let i = crate::ident::live_tab_instead(&p.tabs, p.active, &live)?;
                    Some((p.id, i, p.active_title().unwrap_or_default().to_string(), p.tabs[i].clone()))
                })
                .collect();
            for (pane, i, from, to) in &moves {
                f.root.set_active(*pane, *i);
                tracing::info!("前のタブ「{from}」に窓が無いので、同じ区画の「{to}」を前に出した");
            }
            if !moves.is_empty() {
                changed.push(f.hwnd);
            }
        }
        if !changed.is_empty() {
            app.save();
        }
        changed
    })
    .unwrap_or_default();
    for f in changed {
        relayout(h(f));
    }
}

// ---- 他の所から呼ばれる入口（メッセージで UI スレッドの後回しにする） ----

pub fn post_scan() {
    if MAIN_FRAME.load(Ordering::Acquire) == 0 || SCAN_PENDING.with(|c| c.replace(true)) {
        return;
    }
    unsafe {
        let _ = PostMessageW(Some(main_frame()), WM_APP_SCAN, WPARAM(0), LPARAM(0));
    }
}

pub fn post_panel_gone(panel: isize) {
    unsafe {
        let _ = PostMessageW(Some(main_frame()), WM_APP_PANEL_GONE, WPARAM(panel as usize), LPARAM(0));
    }
}

/// 本体が裏のタブの窓を出そうとした。`how` はログ用（1: 表示 2: 前面 3: 焦点）。
/// 本体の 1 回の操作の中で来た要求をためて、操作が終わってから（投げたメッセージで）まとめて見る
pub fn post_front(panel: isize, how: usize) {
    FRONT_QUEUE.with(|q| q.borrow_mut().push((panel, how)));
    if MAIN_FRAME.load(Ordering::Acquire) != 0 && !FRONT_POSTED.with(|c| c.replace(true)) {
        unsafe {
            let _ = PostMessageW(Some(main_frame()), WM_APP_FRONT, WPARAM(0), LPARAM(0));
        }
    }
}

/// ためた要求を見る。**1 枚だけなら**そのタブを前に出す（「色を編集」で色設定を開くなど）。
/// 2 枚以上をまとめて前面に出したのは本体の並べ直し（外した窓を閉じたときなど）なので、タブは動かさない
pub fn handle_front_requests() {
    FRONT_POSTED.with(|c| c.set(false));
    let reqs: Vec<(isize, usize)> = FRONT_QUEUE.with(|q| q.borrow_mut().drain(..).collect());
    let mut panels: Vec<isize> = reqs.iter().map(|r| r.0).collect();
    panels.sort_unstable();
    panels.dedup();
    match panels.as_slice() {
        [one] => {
            let how = reqs.iter().find(|r| r.0 == *one).map(|r| r.1).unwrap_or(0);
            bring_to_front(*one, how as isize);
        }
        [] => {}
        many => tracing::debug!("本体が {} 枚をまとめて前面に出した（並べ直し）ので、タブは動かさない", many.len()),
    }
}

/// 裏のタブを前に出す（本体が「色を編集」などでその窓を開こうとしたとき）
pub fn bring_to_front(panel: isize, how: isize) {
    let done = with_app(|app| {
        let e = app.embedded.get(&panel)?;
        let (key, frame) = (e.key.clone(), e.frame);
        let full = app.fullscreen.as_ref().map(|s| (s.frame, s.key.clone()));
        let f = app.frame_mut(frame)?;
        let pane = f.root.pane_of(&key)?;
        // 全画面に出している区画は動かさない（本体は再生のときにパネルを前面に出そうとする）
        if full.is_some_and(|(fr, k)| fr == frame && f.root.pane_of(&k) == Some(pane)) {
            return None;
        }
        if f.root.pane(pane)?.active_title() == Some(key.as_str()) && f.maximized.is_none_or(|m| m == pane) {
            return None;
        }
        f.root.activate_title(&key);
        if f.maximized.is_some_and(|m| m != pane) {
            f.maximized = None;
        }
        Some((key, frame))
    })
    .flatten();
    if let Some((key, frame)) = done {
        let how = match how {
            1 => "表示",
            2 => "前面",
            _ => "焦点",
        };
        tracing::info!("本体が「{key}」を出そうとした（{how}）ので、タブを前に出した");
        relayout(h(frame));
        save();
    }
}

pub fn post_refresh_for_panel(panel: isize) {
    unsafe {
        let _ = PostMessageW(Some(main_frame()), WM_APP_REFRESH_PANEL, WPARAM(panel as usize), LPARAM(0));
    }
}

/// 本体が分離の窓を出したその場で呼ばれる（WinEvent）。配置に入れる窓なら真（呼ぶ側がクロークする）。
/// シーン名はここでは読まない（本体の処理の途中なので）。子ウィンドウを持たない窓は、配置にシーンのプレビューがあれば入れる候補とみなす
pub fn wants_window(hwnd: HWND, has_child: bool, title: &str) -> bool {
    if title.is_empty() {
        return false;
    }
    try_app(|app| {
        if app.suspended || app.embedded.contains_key(&raw(hwnd)) {
            return false;
        }
        let main = h(app.main_window);
        if !host::is_panel_window(hwnd, main) {
            return false;
        }
        let by_fp = has_child
            && host::fingerprint(hwnd).and_then(|fp| app.store.fps.get(&fp).cloned()).is_some_and(|k| app.frame_of_key(&k).is_some());
        by_fp || app.frame_of_key(title).is_some() || (!has_child && app.frame_of_key(host::SCENE_PREVIEW).is_some())
    })
    .unwrap_or(false)
}

// ---- はめ込みと並べ方 ----

/// 分離の窓を見回して、配置にあるものをはめ込み、ほかはドラッグを見られるようにする。
/// はめ込まなかった窓のクロークは、本体のメイン窓が見えていれば（起動が済んでいれば）解く。`force` なら必ず解く
pub fn scan(force_uncloak: bool) {
    SCAN_PENDING.with(|c| c.set(false));
    let Some(main) = main_window() else { return };
    let windows = host::enum_panel_windows(main);
    let scenes = scene_names();
    let wins: Vec<crate::ident::Win> = windows.iter().map(|w| host::describe(*w)).collect();
    let keys = with_app(|app| resolve_keys(app, &wins, &scenes)).unwrap_or_else(|| wins.iter().map(|w| w.title.clone()).collect());
    let keyed: Vec<(HWND, String)> = windows.iter().copied().zip(keys).collect();
    // v0.1 はシーンのプレビューを題（シーン名）で覚えていた。そのタブを鍵に書き換える
    if let Some((w, _)) = keyed.iter().find(|(_, k)| k == host::SCENE_PREVIEW) {
        let title = host::title_of(*w);
        with_app(|app| migrate_scene_preview(app, &title));
    }
    // どの窓をどの枠へ入れるかを決める（借りている間は窓に触らない）
    let (plan, suspended, ours): (Vec<(HWND, HWND, String)>, bool, Vec<HWND>) = with_app(|app| {
        let ours: Vec<HWND> = windows.iter().copied().filter(|w| contains_frame(app, *w)).collect();
        if app.suspended {
            return (Vec::new(), true, ours);
        }
        let mut plan = Vec::new();
        for (w, key) in &keyed {
            if app.embedded.contains_key(&raw(*w)) || ours.contains(w) {
                continue;
            }
            if let Some(frame) = app.frame_of_key(key) {
                // 見えていない枠へは入れない（入れるとパネルごと見えなくなる）
                if unsafe { IsWindowVisible(h(frame)).as_bool() } {
                    plan.push((*w, h(frame), key.clone()));
                }
            }
        }
        (plan, false, ours)
    })
    .unwrap_or_default();
    for &w in &windows {
        if !ours.contains(&w) {
            host::hook_float(w);
        }
    }
    let mut touched: Vec<HWND> = Vec::new();
    let mut new: Vec<isize> = Vec::new();
    for (w, frame, key) in plan {
        if let Some(e) = host::embed(w, frame, key) {
            tracing::info!("はめ込んだ: {}", e.key);
            new.push(e.hwnd);
            with_app(|app| {
                remember(app, &e);
                app.embedded.insert(e.hwnd, e);
            });
            if !touched.contains(&frame) {
                touched.push(frame);
            }
        }
    }
    if drop_duplicate_tabs(&new) {
        // 外したタブは、ほかの枠にあったかもしれない
        relayout_all();
    } else {
        for f in touched {
            relayout(f);
        }
    }
    // はめ込まなかった窓のクロークを解く（閉じかけている間は隠したまま）
    if !suspended {
        let started = unsafe { IsWindowVisible(main).as_bool() };
        if started || force_uncloak {
            for c in host::cloaked() {
                let embedded = with_app(|app| app.embedded.contains_key(&c)).unwrap_or(true);
                if !embedded {
                    host::uncloak(h(c));
                }
            }
        }
    }
}

fn migrate_scene_preview(app: &mut App, title: &str) {
    if title.is_empty() || app.frame_of_key(host::SCENE_PREVIEW).is_some() || app.frame_of_key(title).is_none() {
        return;
    }
    for f in &mut app.frames {
        f.root.rename_title(title, host::SCENE_PREVIEW);
    }
    for n in &mut app.store.saved {
        n.layout.main.rename_title(title, host::SCENE_PREVIEW);
        for w in &mut n.layout.windows {
            w.root.rename_title(title, host::SCENE_PREVIEW);
        }
    }
    tracing::info!("タブ「{title}」をシーンのプレビューとして覚え直した");
    app.save();
}

/// 分離の窓が、こちらの枠を中に持っているか（主の枠ごと本体で分離したとき）
fn contains_frame(app: &App, w: HWND) -> bool {
    app.frames.iter().any(|f| unsafe { IsChild(w, h(f.hwnd)).as_bool() })
}

/// 枠の中を並べ直す（区画の矩形・タブ・はめ込んだ窓の位置）
pub fn relayout(frame_hwnd: HWND) {
    let started = std::time::Instant::now();
    let mut tips: Vec<(model::Rect, String)> = Vec::new();
    let moves: Vec<(isize, RECT, bool)> = with_app(|app| {
        let key = raw(frame_hwnd);
        let banner_text = app.save_error_text();
        // 全画面に出している窓は、枠に戻すまで動かさない
        let full = app.fullscreen.as_ref().map(|s| s.panel);
        let embedded: Vec<(isize, String)> =
            app.embedded.values().filter(|e| e.frame == key && Some(e.hwnd) != full).map(|e| (e.hwnd, e.key.clone())).collect();
        // タブの名前（シーンのプレビューは今のシーン名を出す）
        let all_embedded: HashMap<String, isize> = app.embedded.values().map(|e| (e.key.clone(), e.hwnd)).collect();
        let Some(f) = app.frame_mut(key) else { return Vec::new() };
        let labels: HashMap<String, String> =
            f.root.titles().into_iter().map(|k| (k.clone(), host::label(&k, all_embedded.get(&k).copied()))).collect();
        let metrics = frame::metrics(frame_hwnd);
        let client = frame::client_rect(frame_hwnd);
        f.banner = if f.kind == FrameKind::Main && banner_text.is_some() { metrics.banner.min(client.h().max(0)) } else { 0 };
        let area = frame::pane_area(client, f.banner);
        f.layout = model::layout(&f.root, area, metrics.header, metrics.gap, f.maximized);
        let (tabs, buttons) = frame::compute_tabs(frame_hwnd, &f.root, &f.layout, &metrics, &labels, &mut f.tab_scroll);
        f.tabs = tabs;
        f.buttons = buttons;
        tips = f.tabs.iter().filter(|t| t.truncated).map(|t| (t.rect, t.label.clone())).collect();
        if f.banner > 0 {
            if let Some(text) = banner_text {
                tips.push((model::Rect::new(client.l, area.b, client.r, client.b), text));
            }
        }
        let mut moves = Vec::new();
        for (hwnd, k) in embedded {
            let shown = f
                .root
                .pane_of(&k)
                .and_then(|id| Some(f.layout.pane_box(id)?.visible && f.root.pane(id)?.active_title() == Some(k.as_str())))
                .unwrap_or(false);
            let rect = f
                .root
                .pane_of(&k)
                .and_then(|id| {
                    let pane = f.root.pane(id)?;
                    let pb = f.layout.pane_box(id)?;
                    (pb.visible && pane.active_title() == Some(k.as_str())).then_some(pb.body)
                })
                .map(|b| RECT { left: b.l, top: b.t, right: b.r, bottom: b.b })
                .unwrap_or_else(|| {
                    let w = (client.w()).max(100);
                    let hh = (client.h()).max(100);
                    RECT { left: OFFSCREEN, top: OFFSCREEN, right: OFFSCREEN + w, bottom: OFFSCREEN + hh }
                });
            moves.push((hwnd, rect, shown));
        }
        moves
    })
    .unwrap_or_default();
    // 動かすのは、前に出ていて位置が前回と違う窓だけ。隠れている窓（裏のタブ・最大化で隠れた区画）は動かさない。
    // 本体のパネルは大きさが変わるたびに描き直すので、毎回すべてを動かすと実機で 1 回 100 ms を超えた（v0.3.3 の記録）
    let to_move: Vec<(isize, RECT)> = moves
        .iter()
        .filter(|(hwnd, r, shown)| *shown && host::target_of(*hwnd) != Some(*r))
        .map(|(hwnd, r, _)| (*hwnd, *r))
        .collect();
    for (hwnd, r) in &to_move {
        host::set_target(*hwnd, *r);
    }
    let mut bd = crate::check::Breakdown { moved: to_move.len(), ..Default::default() };
    let t_place = std::time::Instant::now();
    host::with_our_move(|| unsafe {
        if to_move.is_empty() {
            return;
        }
        if let Ok(mut dwp) = BeginDeferWindowPos(to_move.len() as i32) {
            for (hwnd, r) in &to_move {
                match DeferWindowPos(
                    dwp,
                    h(*hwnd),
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                ) {
                    Ok(d) => dwp = d,
                    Err(_) => return,
                }
            }
            let _ = EndDeferWindowPos(dwp);
        }
    });
    bd.place = t_place.elapsed();
    // 前に出ているタブだけを表示し、裏のタブは隠す
    let t_show = std::time::Instant::now();
    for (hwnd, _, shown) in &moves {
        match host::set_shown(h(*hwnd), *shown) {
            Some(true) => bd.shown += 1,
            Some(false) => bd.hidden += 1,
            None => {}
        }
    }
    bd.show = t_show.elapsed();
    unsafe {
        let _ = InvalidateRect(Some(frame_hwnd), None, false);
    }
    crate::tooltip::sync(frame_hwnd, tips, frame::metrics(frame_hwnd).tip_width);
    crate::check::record_relayout(started.elapsed(), bd);
    crate::check::post_check();
    // ほかのプラグインに見せるタブの名前の写し
    crate::gather::publish_tabs();
}

pub fn relayout_all() {
    let frames: Vec<isize> = with_app(|app| app.frames.iter().map(|f| f.hwnd).collect()).unwrap_or_default();
    for f in frames {
        relayout(h(f));
    }
}

pub fn save() {
    with_app(|app| app.save());
}

/// 本体の窓が壊された（エリアへ戻された・閉じられた）。タブは灰色で残す
pub fn panel_gone(panel: isize) {
    if crate::fullscreen::panel() == Some(panel) {
        crate::fullscreen::leave("パネルが壊れた");
    }
    let frame = with_app(|app| app.embedded.remove(&panel).map(|e| e.frame)).flatten();
    if let Some(f) = frame {
        relayout(h(f));
    }
}

/// はめ込んだ窓の表示か題が変わった（タブの名前と灰色を描き直す）
pub fn refresh_for_panel(panel: isize) {
    if let Some(f) = with_app(|app| app.embedded.get(&panel).map(|e| e.frame)).flatten() {
        relayout(h(f));
    }
}

/// 鍵を配置から外し、はめ込んでいれば本体の分離の窓に戻す
pub fn remove_key(key: &str, at: Option<POINT>) {
    leave_fullscreen_of(key, "タブを外した");
    // 履歴の名前に入れるタブの表示名は窓の題なので、状態を借りずに読む
    let window = with_app(|app| app.embedded_by_key(key).map(|e| e.hwnd)).flatten();
    let operation = store::op_remove_tab(&host::label(key, window));
    let (e, frames) = with_app(|app| {
        if app.frame_of_key(key).is_some() {
            app.remember_previous(&operation);
        }
        app.remove_key_everywhere(key);
        let k = app.embedded.iter().find(|(_, e)| e.key == key).map(|(k, _)| *k);
        let e = k.and_then(|k| app.embedded.remove(&k));
        app.save();
        (e, app.frames.iter().map(|f| f.hwnd).collect::<Vec<_>>())
    })
    .unwrap_or((None, Vec::new()));
    if let Some(e) = e {
        host::release(&e, at, false);
    }
    for f in frames {
        relayout(h(f));
    }
}

/// 分離の窓（はめ込んでいないもの）を、枠の落とす先へ入れる
pub fn add_window(window: HWND, frame: HWND, target: Target, dock: Dock) {
    add_window_with(window, frame, target, dock, true);
}

/// 分離している窓のうち表示中のものをまとめて、区画（無ければ枠）のタブに取り込む。灰色のタブの埋め替えはせず、全部を足す。
/// 非表示の窓は「パネルを追加」から 1 つずつ足す
pub fn add_all(windows: &[HWND], frame: HWND, pane: Option<u64>) {
    let target = pane.map(Target::Pane).unwrap_or(Target::Root);
    // 取り込みを始める前に、表示中の窓を決める
    let shown: Vec<HWND> =
        windows.iter().copied().filter(|w| unsafe { IsWindow(Some(*w)).as_bool() && IsWindowVisible(*w).as_bool() }).collect();
    for w in shown {
        if unsafe { IsWindow(Some(w)).as_bool() } {
            add_window_with(w, frame, target, Dock::Center, false);
        }
    }
}

/// `fill_gray` が真なら、区画の中央へ落とした本体の窓で、前の灰色のタブを埋める
fn add_window_with(window: HWND, frame: HWND, target: Target, dock: Dock, fill_gray: bool) {
    let scenes = scene_names();
    let win = host::describe(window);
    // 灰色のタブ（窓の無いタブ）を埋めるかを決めるために、今ある分離の窓の題を集める
    let live_titles: Vec<String> = main_window()
        .map(|m| host::enum_panel_windows(m).into_iter().filter(|w| *w != window).map(host::title_of).collect())
        .unwrap_or_default();
    let key = with_app(|app| {
        let key = resolve_keys(app, std::slice::from_ref(&win), &scenes).remove(0);
        // 区画の中央へ落とし、その区画の前のタブが灰色なら、そのタブとして入れる
        let fill = match (target, dock) {
            (Target::Pane(p), Dock::Center) if fill_gray => {
                let active = app.frame(raw(frame)).and_then(|f| f.root.pane(p)).and_then(|p| p.active_title().map(|s| s.to_string()));
                let embedded_keys: std::collections::HashSet<String> = app.embedded.values().map(|e| e.key.clone()).collect();
                crate::ident::placeholder_to_fill(&win, &key, active.as_deref(), &app.all_keys(), &live_titles, &embedded_keys)
            }
            _ => None,
        };
        if let Some(k) = fill {
            tracing::info!("「{}」を灰色のタブ「{k}」として入れた", win.title);
            app.seen.insert(win.id, k.clone());
            return Some(k);
        }
        app.remove_key_everywhere(&key);
        let f = app.frame_mut(raw(frame))?;
        if !f.root.insert(target, &key, dock) {
            f.root.insert(Target::Root, &key, Dock::Center);
        }
        f.maximized = None;
        Some(key)
    })
    .flatten();
    let Some(key) = key else { return };
    host::hook_float(window);
    if let Some(e) = host::embed(window, frame, key) {
        let hwnd = e.hwnd;
        with_app(|app| {
            remember(app, &e);
            app.embedded.insert(e.hwnd, e);
        });
        drop_duplicate_tabs(&[hwnd]);
    }
    with_app(|app| app.save());
    relayout_all();
}

/// タブを動かす（同じ枠の中でも、別の枠へでも）
pub fn move_tab(key: &str, from_pane: u64, drop: Drop) {
    leave_fullscreen_of(key, "タブを移した");
    let moved = with_app(|app| {
        // 1 枚だけの区画を自分の辺や中央へ落とすのは何もしない
        if let Target::Pane(p) = drop.target {
            if p == from_pane {
                let single = app
                    .frames
                    .iter()
                    .find_map(|f| f.root.pane(p))
                    .map(|pane| pane.tabs.len() <= 1)
                    .unwrap_or(true);
                if drop.dock == Dock::Center || single {
                    return None;
                }
            }
        }
        app.remove_key_everywhere(key);
        let f = app.frame_mut(drop.frame)?;
        if !f.root.insert(drop.target, key, drop.dock) {
            f.root.insert(Target::Root, key, Dock::Center);
        }
        f.maximized = None;
        let e = app.embedded.values().find(|e| e.key == key).map(|e| (e.hwnd, e.frame));
        app.save();
        Some(e)
    })
    .flatten();
    let Some(e) = moved else { return };
    if let Some((hwnd, old_frame)) = e {
        if old_frame != drop.frame {
            // 別の枠へ: 親を付け替える（借りずに）
            if let Some(mut e) = with_app(|app| app.embedded.remove(&hwnd)).flatten() {
                host::move_to_frame(&mut e, h(drop.frame));
                with_app(|app| app.embedded.insert(hwnd, e));
            }
        }
    }
    relayout_all();
}

// ---- 分離の窓のドラッグ（host の float_proc から） ----

pub fn float_moving(window: isize, pt: POINT) {
    let start = with_app(|app| match &app.mouse {
        Mouse::None => true,
        Mouse::Dragging(s) => !matches!(s.source, Source::Window { hwnd } if hwnd == window),
        _ => false,
    })
    .unwrap_or(false);
    if start {
        let s = drag::Session::new(Source::Window { hwnd: window });
        with_app(|app| app.mouse = Mouse::Dragging(s));
    }
    drag::update(pt);
}

pub fn float_move_ended(window: isize) {
    let ours = with_app(|app| matches!(&app.mouse, Mouse::Dragging(s) if matches!(s.source, Source::Window { hwnd } if hwnd == window)))
        .unwrap_or(false);
    if ours {
        // 本体の移動の処理が終わってから落とす
        unsafe {
            let _ = PostMessageW(Some(main_frame()), WM_APP_FLOAT_DROP, WPARAM(window as usize), LPARAM(0));
        }
    }
}

pub fn float_drop(window: isize) {
    let session = with_app(|app| match std::mem::replace(&mut app.mouse, Mouse::None) {
        Mouse::Dragging(s) => Some(s),
        other => {
            app.mouse = other;
            None
        }
    })
    .flatten();
    let Some(s) = session else { return };
    drag::hide_overlay();
    // Esc で取り消すと OS が窓を運び始めの位置へ戻す。戻っていたら落とさない
    if !drag::window_was_moved(&s) {
        return;
    }
    if let (Source::Window { hwnd }, Some(d)) = (&s.source, s.drop) {
        if *hwnd == window && unsafe { IsWindow(Some(h(window))).as_bool() } {
            add_window(h(window), h(d.frame), d.target, d.dock);
        }
    }
}

// ---- 終了と再開 ----

/// メイン窓の WM_CLOSE: 今の配置を保存してから、全部を本体の分離の窓に戻す（クロークで隠したまま）
pub fn before_host_close() {
    crate::fullscreen::leave("本体の終了");
    let list: Vec<Embedded> = with_app(|app| {
        if app.suspended {
            return Vec::new();
        }
        app.save();
        app.suspended = true;
        app.mouse = Mouse::None;
        app.embedded.drain().map(|(_, e)| e).collect()
    })
    .unwrap_or_default();
    drag::hide_overlay();
    if !list.is_empty() {
        tracing::info!("終了の前に {} 枚を本体の分離の窓に戻した。{}", list.len(), crate::check::summary_line());
    }
    for e in &list {
        host::release(e, None, true);
    }
}

pub fn schedule_resume() {
    unsafe {
        let f = main_frame();
        if IsWindow(Some(f)).as_bool() {
            SetTimer(Some(f), TIMER_RESUME, 1000, None);
        }
    }
}

/// 閉じるのが取り消されていたら、はめ込み直す
pub fn resume() {
    unsafe {
        let _ = KillTimer(Some(main_frame()), TIMER_RESUME);
    }
    let alive = main_window().map(|m| unsafe { IsWindow(Some(m)).as_bool() && IsWindowVisible(m).as_bool() }).unwrap_or(false);
    if !alive {
        return;
    }
    let resumed = with_app(|app| std::mem::replace(&mut app.suspended, false)).unwrap_or(false);
    if resumed {
        tracing::info!("閉じるのが取り消されたので、はめ込み直す");
        scan(true);
    }
}

/// 全部を本体の分離の窓に戻す（枠が壊れるとき・プラグインが外れるとき・配置の切り替え）
pub fn release_all(hide: bool) {
    crate::fullscreen::leave("パネルを本体へ戻す");
    let list: Vec<Embedded> = with_app(|app| app.embedded.drain().map(|(_, e)| e).collect()).unwrap_or_default();
    for e in &list {
        host::release(e, None, hide);
    }
}

/// 枠に入っているものだけを戻す（別窓を閉じるとき・枠が隠れたとき）
pub fn release_frame(frame: isize) {
    if with_app(|a| a.fullscreen.as_ref().is_some_and(|s| s.frame == frame)).unwrap_or(false) {
        crate::fullscreen::leave("枠が隠れた・閉じた");
    }
    let list: Vec<Embedded> = with_app(|app| {
        let keys: Vec<isize> = app.embedded.iter().filter(|(_, e)| e.frame == frame).map(|(k, _)| *k).collect();
        keys.into_iter().filter_map(|k| app.embedded.remove(&k)).collect()
    })
    .unwrap_or_default();
    for e in &list {
        host::release(e, None, false);
    }
}

// ---- 別窓と配置の切り替え ----

pub fn open_float(rect: Option<[i32; 4]>, root: Node) -> Option<HWND> {
    let main = main_window()?;
    let r = rect.filter(|r| on_screen(r)).unwrap_or_else(|| default_float_rect(main));
    let hwnd = frame::create_float(main, r)?;
    with_app(|app| app.frames.push(Frame::new(raw(hwnd), FrameKind::Float, root)));
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    relayout(hwnd);
    Some(hwnd)
}

fn on_screen(r: &[i32; 4]) -> bool {
    let rect = RECT { left: r[0], top: r[1], right: r[0] + r[2], bottom: r[1] + r[3] };
    r[2] > 50 && r[3] > 50 && unsafe { !MonitorFromRect(&rect, MONITOR_DEFAULTTONULL).is_invalid() }
}

fn default_float_rect(main: HWND) -> [i32; 4] {
    let mut m = RECT::default();
    unsafe {
        let _ = GetWindowRect(main, &mut m);
    }
    [m.left + 80, m.top + 80, 800, 600]
}

/// 別窓の × : 中身を本体の分離の窓に戻し、配置から別窓を外す
pub fn close_float(frame: isize) {
    with_app(|app| app.remember_previous(store::OP_CLOSE_FLOAT));
    release_frame(frame);
    with_app(|app| {
        app.frames.retain(|f| f.hwnd != frame);
        app.save();
    });
    unsafe {
        let _ = DestroyWindow(h(frame));
    }
}

/// `new` なら空の別窓を 1 枚開く。偽なら起動時: 前回の別窓を開き直す（1 回だけ）
pub fn open_saved_or_new_float(new: bool) {
    if new {
        open_float(None, Node::default());
        save();
        return;
    }
    let windows = with_app(|app| {
        if app.frames.iter().any(|f| f.kind == FrameKind::Float) {
            return Vec::new();
        }
        app.store.current.windows.clone()
    })
    .unwrap_or_default();
    for w in windows {
        open_float(Some(w.rect), w.root);
    }
    scan(false);
}

/// 保存した配置へ切り替える
pub fn switch_to(index: usize) {
    let set = with_app(|app| app.store.saved.get(index).map(|n| n.layout.clone())).flatten();
    let Some(mut set) = set else {
        tracing::info!("配置 {} は保存されていない", index + 1);
        return;
    };
    set.renumber();
    with_app(|app| {
        app.user_touched = true;
        app.remember_previous(store::OP_SWITCH);
    });
    apply_set(set);
    tracing::info!("配置 {} に切り替えた", index + 1);
}

/// 配置を覚える操作を直に呼ぶ（テスト用）
#[cfg(test)]
pub fn remember_previous_for_test() {
    with_app(|app| app.remember_previous(store::OP_SWITCH));
}

/// 直前の配置（履歴の 1 番目）に戻す。戻す前の配置が次の「直前の配置」になる（行き来できる）
pub fn restore_previous() {
    restore_history(0);
}

/// 配置の履歴の `index` 番目（0 が最新）に戻す。選んだ項目は履歴から抜き、戻す前の配置を先頭に入れる
pub fn restore_history(index: usize) {
    let picked = with_app(|app| {
        if index >= app.store.history.len() {
            return None;
        }
        app.user_touched = true;
        // 本体が閉じる途中は履歴を変えない
        let picked = if app.suspended {
            app.store.history[index].clone()
        } else {
            let current = app.current_set();
            app.store.swap_history(index, current)?
        };
        Some((picked, app.store.history.len()))
    })
    .flatten();
    let Some((picked, count)) = picked else {
        tracing::info!("直前の配置はまだ無い（配置の切り替え・別窓を閉じる・タブを外す操作の後に使える）");
        return;
    };
    let mut set = picked.layout;
    set.renumber();
    apply_set(set);
    if index == 0 {
        tracing::info!("直前の配置に戻した（項目の名前: {}、履歴 {count} 件）", picked.name);
    } else {
        tracing::info!("配置の履歴の {} 番目に戻した（項目の名前: {}、履歴 {count} 件）", index + 1, picked.name);
    }
}

/// 配置の履歴の項目を探し直す。`was` はメニューを出したときの番号（そこが同じ項目ならそれを使う）
pub fn find_history(entry: &Named, was: usize) -> Option<usize> {
    let same = |n: &Named| n.name == entry.name && n.layout.same_content(&entry.layout);
    with_app(|app| {
        let history = &app.store.history;
        if history.get(was).is_some_and(same) {
            return Some(was);
        }
        history.iter().position(same)
    })
    .flatten()
}

pub fn apply_set(set: LayoutSet) {
    crate::fullscreen::leave("配置の切り替え");
    // 入れ替えの間は窓を隠しておく（新しい配置に無いものは、見回りの最後に出す）
    release_all(true);
    let floats: Vec<isize> = with_app(|app| {
        let floats = app.frames.iter().filter(|f| f.kind == FrameKind::Float).map(|f| f.hwnd).collect();
        app.frames.retain(|f| f.kind == FrameKind::Main);
        if let Some(f) = app.frames.first_mut() {
            f.root = set.main.clone();
            f.maximized = None;
        }
        floats
    })
    .unwrap_or_default();
    for f in floats {
        unsafe {
            let _ = DestroyWindow(h(f));
        }
    }
    for w in set.windows {
        open_float(Some(w.rect), w.root);
    }
    scan(true);
    relayout_all();
    save();
}

/// 今の配置に名前を付けて保存する。ファイルに書けなければ、利用者に出す文
pub fn save_as(name: &str) -> Result<(), String> {
    let error = with_app(|app| {
        let layout = app.current_set();
        if let Some(n) = app.store.saved.iter_mut().find(|n| n.name == name) {
            n.layout = layout;
        } else {
            app.store.saved.push(Named { name: name.to_string(), layout });
        }
        app.save();
        app.save_error_text()
    })
    .flatten();
    match error {
        Some(e) => Err(format!("配置「{name}」\n{e}")),
        None => {
            tracing::info!("配置「{name}」を保存した");
            Ok(())
        }
    }
}

/// 保存した配置を今の配置で上書きする。ファイルに書けなければ、利用者に出す文
pub fn overwrite(index: usize) -> Result<(), String> {
    let result = with_app(|app| {
        let layout = app.current_set();
        let name = app.store.saved.get_mut(index).map(|n| {
            n.layout = layout;
            n.name.clone()
        })?;
        app.save();
        Some((name, app.save_error_text()))
    })
    .flatten();
    match result {
        Some((name, Some(e))) => Err(format!("配置「{name}」\n{e}")),
        Some((name, None)) => {
            tracing::info!("配置「{name}」を保存した");
            Ok(())
        }
        None => Ok(()),
    }
}

/// 保存した配置を名前で探し直す。`was` はメニューを出したときの番号（そこが同じ名前ならそれを使う）
pub fn find_saved(name: &str, was: usize) -> Option<usize> {
    with_app(|app| {
        let saved = &app.store.saved;
        if saved.get(was).is_some_and(|n| n.name == name) {
            return Some(was);
        }
        saved.iter().position(|n| n.name == name)
    })
    .flatten()
}

/// 保存した配置の名前を変える
pub fn rename_saved(index: usize, name: &str) -> Result<(), String> {
    with_app(|app| {
        app.store.rename_saved(index, name)?;
        app.save();
        Ok(())
    })
    .unwrap_or_else(|| Err("今は変えられません".to_string()))
}

/// 保存した配置を上か下へ移す（先頭の 5 つが編集メニューの「配置 1〜5」）
pub fn move_saved(index: usize, up: bool) {
    with_app(|app| {
        if app.store.move_saved(index, up) {
            app.save();
        }
    });
}

// ---- タブと区画の操作 ----

/// 全画面に出しているタブを動かす前に、枠へ戻す
fn leave_fullscreen_of(key: &str, reason: &str) {
    if with_app(|a| a.fullscreen.as_ref().is_some_and(|s| s.key == key)).unwrap_or(false) {
        crate::fullscreen::leave(reason);
    }
}

/// 区画の「再生中はこの区画を全画面にする」を入れ替える。印は配置の中で 1 区画だけ
pub fn toggle_play_fullscreen(frame_hwnd: isize, pane: u64) {
    with_app(|app| {
        let Some(was) = app.frame(frame_hwnd).and_then(|f| f.root.pane(pane)).map(|p| p.play_fullscreen) else { return };
        app.user_touched = true;
        for f in &mut app.frames {
            f.root.clear_play_fullscreen();
        }
        if let Some(p) = app.frame_mut(frame_hwnd).and_then(|f| f.root.pane_mut(pane)) {
            p.play_fullscreen = !was;
        }
        app.save();
    });
}

/// 区画の `index` 番目のタブを前に出して、見える位置へ送り、焦点を移す
pub fn select_tab(frame_hwnd: isize, pane: u64, index: usize) {
    let panel = with_app(|app| {
        app.user_touched = true;
        app.last_pane = Some((frame_hwnd, pane));
        let f = app.frame_mut(frame_hwnd)?;
        f.root.set_active(pane, index);
        // 前と同じタブを選んでも見える位置へ送る
        f.tab_scroll.entry(pane).or_insert((0, usize::MAX)).1 = usize::MAX;
        let key = f.root.pane(pane)?.active_title()?.to_string();
        app.embedded_by_key(&key).map(|e| e.hwnd)
    })
    .flatten();
    relayout(h(frame_hwnd));
    if let Some(p) = panel {
        host::activate_panel(h(p));
    }
    save();
}

/// 区画の操作の対象: キーの焦点がある窓を含む区画、無ければ最後に押した区画
fn target_pane() -> Option<(isize, u64)> {
    let focus = unsafe { GetFocus() };
    with_app(|app| {
        let focused = (!focus.0.is_null())
            .then(|| app.embedded.values().find(|e| e.hwnd == raw(focus) || unsafe { IsChild(h(e.hwnd), focus).as_bool() }))
            .flatten()
            .and_then(|e| Some((e.frame, app.frame(e.frame)?.root.pane_of(&e.key)?)));
        focused.or_else(|| app.last_pane.filter(|(fr, p)| app.frame(*fr).is_some_and(|f| f.root.pane(*p).is_some())))
    })
    .flatten()
}

/// 編集メニューの区画の操作
pub fn pane_op(op: PaneOp) {
    let Some((frame_hwnd, pane)) = target_pane() else {
        tracing::info!("「{}」の対象の区画が無い（パネルか見出しを 1 回押してから使う）", op.menu_name());
        return;
    };
    match op {
        PaneOp::NextTab | PaneOp::PrevTab => {
            let step = if op == PaneOp::NextTab { 1 } else { -1 };
            let index = with_app(|app| {
                let mut root = app.frame(frame_hwnd)?.root.clone();
                root.cycle_active(pane, step)?;
                root.pane(pane).map(|p| p.active)
            })
            .flatten();
            match index {
                Some(i) => select_tab(frame_hwnd, pane, i),
                None => tracing::info!("「{}」: この区画のタブは 1 枚以下", op.menu_name()),
            }
        }
        PaneOp::Maximize => {
            with_app(|app| {
                app.user_touched = true;
                app.last_pane = Some((frame_hwnd, pane));
            });
            frame::toggle_maximize(h(frame_hwnd), pane);
        }
        PaneOp::MoveToNextPane => {
            let plan = with_app(|app| {
                let f = app.frame(frame_hwnd)?;
                let key = f.root.pane(pane)?.active_title()?.to_string();
                let next = f.root.next_pane(pane)?;
                Some((key, next))
            })
            .flatten();
            let Some((key, next)) = plan else {
                tracing::info!("「{}」: 移す先の区画か、移すタブが無い", op.menu_name());
                return;
            };
            with_app(|app| {
                app.user_touched = true;
                app.last_pane = Some((frame_hwnd, next));
            });
            move_tab(&key, pane, Drop { frame: frame_hwnd, target: Target::Pane(next), dock: Dock::Center });
            if let Some(p) = with_app(|app| app.embedded_by_key(&key).map(|e| e.hwnd)).flatten() {
                host::activate_panel(h(p));
            }
        }
    }
}

pub fn delete_saved(index: usize) {
    with_app(|app| {
        if index < app.store.saved.len() {
            app.store.saved.remove(index);
        }
        app.save();
    });
}
