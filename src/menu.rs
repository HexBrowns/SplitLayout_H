//! 右クリックメニューと、配置の名前を聞く小さな窓

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetStockObject, DEFAULT_GUI_FONT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::EM_SETSEL;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::{self, with_app};
use crate::frame;
use crate::help;
use crate::host::{self, h, raw};
use crate::model::{Dock, Target};

const ID_ADD: usize = 1000;
const ID_SWITCH: usize = 2000;
const ID_OVERWRITE: usize = 3000;
const ID_DELETE: usize = 4000;
const ID_REMOVE_TAB: usize = 10;
const ID_MAXIMIZE: usize = 11;
const ID_SAVE_AS: usize = 12;
const ID_OPEN_FLOAT: usize = 13;
const ID_HELP: usize = 14;
pub(crate) const ID_ADD_ALL: usize = 15;
const ID_RESTORE: usize = 16;
const ID_PLAY_FULL: usize = 17;
const ID_RENAME: usize = 5000;
const ID_UP: usize = 6000;
const ID_DOWN: usize = 7000;
pub(crate) const ID_HISTORY: usize = 8000;

const HISTORY_MENU: &str = "配置の履歴";
/// 配置の履歴の項目に出す、タブ名の並びの長さの上限（文字数）
const HISTORY_TABS_CHARS: usize = 40;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 名前の `&` が下線の指定にならないようにする
fn plain(text: &str) -> String {
    text.replace('&', "&&")
}

/// メニューの文字列を、メニューを壊すまで持っておく
struct Builder {
    strings: Vec<Vec<u16>>,
}

impl Builder {
    fn item(&mut self, menu: HMENU, id: usize, text: &str, enabled: bool) {
        self.strings.push(wide(&plain(text)));
        let flags = if enabled { MF_STRING } else { MF_STRING | MF_GRAYED };
        unsafe {
            let _ = AppendMenuW(menu, flags, id, PCWSTR(self.strings.last().unwrap().as_ptr()));
        }
    }
    fn sub(&mut self, menu: HMENU, sub: HMENU, text: &str, enabled: bool) {
        self.strings.push(wide(&plain(text)));
        let flags = if enabled { MF_POPUP } else { MF_POPUP | MF_GRAYED };
        unsafe {
            let _ = AppendMenuW(menu, flags, sub.0 as usize, PCWSTR(self.strings.last().unwrap().as_ptr()));
        }
    }
    fn sep(&mut self, menu: HMENU) {
        unsafe {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        }
    }
}

pub fn show(hwnd: HWND, x: i32, y: i32) {
    // 区画と、今の状態を読む
    let Some(info) = with_app(|app| {
        let f = app.frame(raw(hwnd))?;
        let pane = f.layout.pane_at(x, y).map(|p| p.id);
        let active = pane.and_then(|id| f.root.pane(id)).and_then(|p| p.active_title().map(|s| s.to_string()));
        let active_label = active.as_ref().map(|k| f.tabs.iter().find(|t| t.key == *k).map(|t| t.label.clone()).unwrap_or_else(|| host::label(k, None)));
        let maximized = pane.is_some() && f.maximized == pane;
        let play_full = pane.and_then(|id| f.root.pane(id)).is_some_and(|p| p.play_fullscreen);
        let names: Vec<String> = app.store.saved.iter().map(|n| n.name.clone()).collect();
        let keys = app.all_keys();
        let embedded: Vec<isize> = app.embedded.keys().copied().collect();
        let frames: Vec<isize> = app.frames.iter().map(|f| f.hwnd).collect();
        let history = app.store.history.clone();
        let windows: HashMap<String, isize> = app.embedded.values().map(|e| (e.key.clone(), e.hwnd)).collect();
        Some((pane, active, active_label, maximized, play_full, names, keys, embedded, frames, app.main_window, history, windows))
    })
    .flatten() else {
        return;
    };
    let (pane, active, active_label, maximized, play_full, names, keys, embedded, frames, main, history, windows) = info;
    // タブの名前は窓の題を読むので、状態を借りずに作る
    let history_labels: Vec<String> = history
        .iter()
        .map(|n| {
            let tabs: Vec<String> = n.layout.titles().iter().map(|k| host::label(k, windows.get(k).copied())).collect();
            history_label(&n.name, &tabs)
        })
        .collect();

    // 足せるパネル: 分離していて、どの枠にも入っておらず、配置にも無いもの（こちらの枠を中に持つ窓は除く）
    let scenes = app::scene_names();
    let addable: Vec<(HWND, String, bool)> = host::enum_panel_windows(h(main))
        .into_iter()
        .filter(|w| !embedded.contains(&raw(*w)))
        .filter(|w| !frames.iter().any(|f| unsafe { IsChild(*w, h(*f)).as_bool() }))
        .map(|w| (w, host::panel_key(w, &scenes), unsafe { IsWindowVisible(w).as_bool() }))
        .filter(|(_, k, _)| !keys.contains(k))
        .map(|(w, k, v)| (w, host::label(&k, Some(raw(w))), v))
        .collect();

    let mut b = Builder { strings: Vec::new() };
    let cmd = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let add = CreatePopupMenu().unwrap_or_default();
        if addable.is_empty() {
            b.item(add, 0, "（分離した窓がありません。本体で「ウィンドウを分離」してください）", false);
        }
        for (i, (_, t, vis)) in addable.iter().enumerate() {
            let label = if *vis { t.clone() } else { format!("{t}（非表示）") };
            b.item(add, ID_ADD + i, &label, true);
        }
        b.sub(menu, add, "パネルを追加", true);
        // まとめて取り込むのは表示中の窓だけ（非表示の窓は「パネルを追加」から 1 つずつ足す）
        b.item(menu, ID_ADD_ALL, "分離している窓をすべてこの区画に取り込む", addable.iter().any(|a| a.2));
        match &active_label {
            Some(t) => b.item(menu, ID_REMOVE_TAB, &format!("「{t}」を外す（本体の分離した窓に戻す）"), true),
            None => b.item(menu, ID_REMOVE_TAB, "タブを外す", false),
        }
        b.item(menu, ID_MAXIMIZE, if maximized { "元に戻す" } else { "この区画を広げる" }, pane.is_some());
        b.item(menu, ID_PLAY_FULL, "再生中はこの区画を全画面にする", pane.is_some());
        if play_full {
            let _ = CheckMenuItem(menu, ID_PLAY_FULL as u32, MF_CHECKED.0);
        }
        b.sep(menu);

        b.item(menu, ID_RESTORE, "直前の配置に戻す", !history.is_empty());
        let past = CreatePopupMenu().unwrap_or_default();
        for (i, label) in history_labels.iter().enumerate() {
            b.item(past, ID_HISTORY + i, label, true);
        }
        b.sub(menu, past, HISTORY_MENU, !history.is_empty());
        let layouts = CreatePopupMenu().unwrap_or_default();
        b.item(layouts, ID_SAVE_AS, "名前を付けて保存…", true);
        b.sep(layouts);
        if names.is_empty() {
            b.item(layouts, 0, "（保存した配置はありません）", false);
        }
        for (i, n) in names.iter().enumerate() {
            let label = if i < 5 { format!("{}  {n}", i + 1) } else { n.clone() };
            b.item(layouts, ID_SWITCH + i, &label, true);
        }
        if !names.is_empty() {
            b.sep(layouts);
            let over = CreatePopupMenu().unwrap_or_default();
            let rename = CreatePopupMenu().unwrap_or_default();
            let up = CreatePopupMenu().unwrap_or_default();
            let down = CreatePopupMenu().unwrap_or_default();
            let del = CreatePopupMenu().unwrap_or_default();
            for (i, n) in names.iter().enumerate() {
                b.item(over, ID_OVERWRITE + i, n, true);
                b.item(rename, ID_RENAME + i, n, true);
                b.item(up, ID_UP + i, n, i > 0);
                b.item(down, ID_DOWN + i, n, i + 1 < names.len());
                b.item(del, ID_DELETE + i, n, true);
            }
            b.sub(layouts, over, "今の配置で上書き", true);
            b.sub(layouts, rename, "名前の変更", true);
            b.sub(layouts, up, "上へ移す", names.len() > 1);
            b.sub(layouts, down, "下へ移す", names.len() > 1);
            b.sub(layouts, del, "削除", true);
        }
        b.sub(menu, layouts, "配置", true);
        b.item(menu, ID_OPEN_FLOAT, "別窓を開く", true);
        b.sep(menu);
        b.item(menu, ID_HELP, "使い方", true);

        let mut pt = POINT { x, y };
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut pt);
        let cmd = track(menu, pt, hwnd);
        let _ = DestroyMenu(menu);
        cmd
    };

    match cmd {
        0 => {}
        ID_REMOVE_TAB => {
            if let Some(t) = active {
                app::remove_key(&t, None);
            }
        }
        ID_MAXIMIZE => {
            if let Some(p) = pane {
                frame::toggle_maximize(hwnd, p);
            }
        }
        ID_PLAY_FULL => {
            if let Some(p) = pane {
                app::toggle_play_fullscreen(raw(hwnd), p);
            }
        }
        ID_SAVE_AS => {
            if let Some(name) = ask_text(hwnd, "配置を名前を付けて保存", "") {
                let exists = names.contains(&name);
                if !exists || confirm(hwnd, &format!("「{name}」を今の配置で上書きしますか？")) {
                    if let Err(e) = app::save_as(&name) {
                        alert(hwnd, &e);
                    }
                }
            }
        }
        ID_OPEN_FLOAT => {
            app::open_saved_or_new_float(true);
        }
        ID_HELP => help::show(h(main)),
        ID_RESTORE => app::restore_previous(),
        c if (ID_HISTORY..ID_HISTORY + history.len()).contains(&c) => {
            let was = c - ID_HISTORY;
            // メニューを出している間に履歴が変わることがあるので、内容で探し直す
            match app::find_history(&history[was], was) {
                Some(i) => app::restore_history(i),
                None => alert(hwnd, "選んだ配置は履歴から消えています。メニューを開き直してください"),
            }
        }
        ID_ADD_ALL => {
            let windows: Vec<HWND> = addable.iter().filter(|a| a.2).map(|a| a.0).collect();
            app::add_all(&windows, hwnd, pane);
        }
        c if (ID_ADD..ID_ADD + addable.len()).contains(&c) => {
            let (w, _, _) = &addable[c - ID_ADD];
            let target = pane.map(Target::Pane).unwrap_or(Target::Root);
            app::add_window(*w, hwnd, target, Dock::Center);
        }
        c if (ID_SWITCH..ID_SWITCH + names.len()).contains(&c) => {
            if let Some(i) = relocate(hwnd, &names, c - ID_SWITCH) {
                app::switch_to(i);
            }
        }
        c if (ID_OVERWRITE..ID_OVERWRITE + names.len()).contains(&c) => {
            let was = c - ID_OVERWRITE;
            if confirm(hwnd, &format!("「{}」を今の配置で上書きしますか？", names[was])) {
                if let Some(Err(e)) = relocate(hwnd, &names, was).map(app::overwrite) {
                    alert(hwnd, &e);
                }
            }
        }
        c if (ID_RENAME..ID_RENAME + names.len()).contains(&c) => {
            let was = c - ID_RENAME;
            if let Some(name) = ask_text(hwnd, "配置の名前の変更", &names[was]) {
                if let Some(Err(e)) = relocate(hwnd, &names, was).map(|i| app::rename_saved(i, &name)) {
                    alert(hwnd, &e);
                }
            }
        }
        c if (ID_UP..ID_UP + names.len()).contains(&c) => {
            if let Some(i) = relocate(hwnd, &names, c - ID_UP) {
                app::move_saved(i, true);
            }
        }
        c if (ID_DOWN..ID_DOWN + names.len()).contains(&c) => {
            if let Some(i) = relocate(hwnd, &names, c - ID_DOWN) {
                app::move_saved(i, false);
            }
        }
        c if (ID_DELETE..ID_DELETE + names.len()).contains(&c) => {
            let was = c - ID_DELETE;
            if confirm(hwnd, &format!("保存した配置「{}」を削除しますか？", names[was])) {
                if let Some(i) = relocate(hwnd, &names, was) {
                    app::delete_saved(i);
                }
            }
        }
        _ => {}
    }
}

/// 配置の履歴の項目の文「操作の名前: タブ名の並び」。長い並びは、入る分だけ出して残りは枚数にする
fn history_label(operation: &str, tabs: &[String]) -> String {
    let mut list = String::new();
    let mut shown = 0;
    for t in tabs {
        if shown > 0 {
            if list.chars().count() + 1 + t.chars().count() > HISTORY_TABS_CHARS {
                break;
            }
            list.push('、');
        }
        list.push_str(t);
        shown += 1;
    }
    // 1 枚目の名前だけで上限を超えるとき
    if list.chars().count() > HISTORY_TABS_CHARS {
        list = list.chars().take(HISTORY_TABS_CHARS).collect();
        list.push('…');
    }
    if tabs.is_empty() {
        list.push_str("（タブなし）");
    } else if shown < tabs.len() {
        list.push_str(&format!(" ほか {} 枚", tabs.len() - shown));
    }
    format!("{operation}: {list}")
}

/// メニューで選んだ配置の今の番号。メニューや確認の窓が出ている間に並びが変わるので、名前で探し直す
fn relocate(hwnd: HWND, names: &[String], was: usize) -> Option<usize> {
    let name = names.get(was)?;
    let found = app::find_saved(name, was);
    if found.is_none() {
        alert(hwnd, &format!("保存した配置「{name}」が見つかりません。メニューを開き直してください"));
    }
    found
}

/// ポップアップメニューを出して、選ばれた番号を返す（0 は選ばれなかった）
#[cfg(not(test))]
fn track(menu: HMENU, pt: POINT, hwnd: HWND) -> usize {
    unsafe { TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, Some(0), hwnd, None).0 as usize }
}

#[cfg(test)]
thread_local! {
    static POPUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
thread_local! {
    /// 次のメニューで選んだことにする番号（0 は選ばない）
    static CHOICE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// 最後に出そうとしたメニューの「配置の履歴」（灰色か, 項目の文）
    static LAST_HISTORY: RefCell<Option<(bool, Vec<String>)>> = const { RefCell::new(None) };
    /// 最後に出そうとしたメニューの「すべて取り込む」が灰色か
    static LAST_ADD_ALL_GRAYED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// テストはメニューを画面に出さず、出そうとした回数を数えて、`choose_next` の番号を返す（モーダルのメニューで止まらないように）
#[cfg(test)]
fn track(menu: HMENU, _pt: POINT, _hwnd: HWND) -> usize {
    POPUPS.with(|c| c.set(c.get() + 1));
    LAST_HISTORY.with(|h| *h.borrow_mut() = read_history_menu(menu));
    let state = unsafe { GetMenuState(menu, ID_ADD_ALL as u32, MF_BYCOMMAND) };
    LAST_ADD_ALL_GRAYED.with(|c| c.set((state != u32::MAX).then(|| state & MF_GRAYED.0 != 0)));
    CHOICE.with(|c| c.replace(0))
}

#[cfg(test)]
pub fn last_add_all_grayed() -> Option<bool> {
    LAST_ADD_ALL_GRAYED.with(|c| c.get())
}

#[cfg(test)]
fn menu_text(menu: HMENU, index: i32) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetMenuStringW(menu, index as u32, Some(&mut buf), MF_BYPOSITION) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

#[cfg(test)]
fn read_history_menu(menu: HMENU) -> Option<(bool, Vec<String>)> {
    unsafe {
        let i = (0..GetMenuItemCount(Some(menu))).find(|i| menu_text(menu, *i) == HISTORY_MENU)?;
        let grayed = GetMenuState(menu, i as u32, MF_BYPOSITION) & MF_GRAYED.0 != 0;
        let sub = GetSubMenu(menu, i);
        Some((grayed, (0..GetMenuItemCount(Some(sub))).map(|k| menu_text(sub, k)).collect()))
    }
}

#[cfg(test)]
pub fn choose_next(id: usize) {
    CHOICE.with(|c| c.set(id));
}

#[cfg(test)]
pub fn last_history_menu() -> Option<(bool, Vec<String>)> {
    LAST_HISTORY.with(|h| h.borrow().clone())
}

#[cfg(test)]
pub fn popups() -> usize {
    POPUPS.with(|c| c.get())
}

/// 区画の全タブの一覧（タブが収まらない見出しのボタン）。選ぶと前に出して、見える位置へ送る。`x` `y` は枠のクライアント座標
pub fn show_tab_list(hwnd: HWND, pane: u64, x: i32, y: i32) {
    let Some((tabs, active)) = with_app(|app| {
        let f = app.frame(raw(hwnd))?;
        let p = f.root.pane(pane)?;
        let tabs: Vec<(String, Option<String>, Option<isize>)> = p
            .tabs
            .iter()
            .map(|k| {
                let shown = f.tabs.iter().find(|t| t.key == *k).map(|t| t.label.clone());
                (k.clone(), shown, app.embedded_by_key(k).map(|e| e.hwnd))
            })
            .collect();
        Some((tabs, p.active))
    })
    .flatten() else {
        return;
    };
    let mut b = Builder { strings: Vec::new() };
    let cmd = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        for (i, (key, shown, window)) in tabs.iter().enumerate() {
            let label = shown.clone().unwrap_or_else(|| host::label(key, *window));
            b.item(menu, i + 1, &label, true);
        }
        let _ = CheckMenuItem(menu, (active + 1) as u32, MF_CHECKED.0);
        let mut pt = POINT { x, y };
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut pt);
        let cmd = track(menu, pt, hwnd);
        let _ = DestroyMenu(menu);
        cmd
    };
    let Some((key, _, _)) = cmd.checked_sub(1).and_then(|i| tabs.get(i)) else { return };
    // メニューを出している間にタブが動いていることがあるので、鍵で探し直す
    let index = with_app(|app| app.frame(raw(hwnd))?.root.pane(pane)?.tabs.iter().position(|t| t == key)).flatten();
    if let Some(i) = index {
        app::select_tab(raw(hwnd), pane, i);
    }
}

fn alert(hwnd: HWND, text: &str) {
    let t = wide(text);
    unsafe {
        MessageBoxW(Some(root_of(hwnd)), PCWSTR(t.as_ptr()), w!("分割レイアウト"), MB_OK | MB_ICONWARNING);
    }
}

fn root_of(hwnd: HWND) -> HWND {
    unsafe { GetAncestor(hwnd, GA_ROOT) }
}

fn confirm(hwnd: HWND, text: &str) -> bool {
    let t = wide(text);
    unsafe { MessageBoxW(Some(root_of(hwnd)), PCWSTR(t.as_ptr()), w!("分割レイアウト"), MB_YESNO | MB_ICONQUESTION) == IDYES }
}

// ---- 名前を聞く窓 ----

const INPUT_CLASS: PCWSTR = w!("SplitLayout_H_Input");
pub(crate) const ID_EDIT: i32 = 100;
pub(crate) const ID_OK: i32 = 1;
const ID_CANCEL: i32 = 2;
const ID_LABEL: i32 = 101;

thread_local! {
    /// 0: 入力中、1: OK、2: 取り消し
    static INPUT_RESULT: Cell<u8> = const { Cell::new(0) };
    static INPUT_TEXT: RefCell<String> = const { RefCell::new(String::new()) };
}

unsafe extern "system" fn input_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    crate::guard::run("input_proc", || input_proc_inner(hwnd, msg, wp, lp)).unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp))
}

unsafe fn input_proc_inner(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = (wp.0 & 0xFFFF) as i32;
            if id == ID_OK || id == ID_CANCEL {
                finish_input(hwnd, id == ID_OK);
                return LRESULT(0);
            }
            if id == ID_EDIT && ((wp.0 >> 16) & 0xFFFF) as u32 == EN_CHANGE {
                update_ok(hwnd);
                return LRESULT(0);
            }
        }
        WM_CLOSE => {
            finish_input(hwnd, false);
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

/// 入力欄の文字（前後の空白を除く）
unsafe fn edit_text(hwnd: HWND) -> String {
    let Ok(edit) = GetDlgItem(Some(hwnd), ID_EDIT) else { return String::new() };
    let mut buf = [0u16; 256];
    let n = GetWindowTextW(edit, &mut buf);
    String::from_utf16_lossy(&buf[..n.max(0) as usize]).trim().to_string()
}

/// 名前が空の間は OK を押せない
unsafe fn update_ok(hwnd: HWND) {
    if let Ok(ok) = GetDlgItem(Some(hwnd), ID_OK) {
        let _ = EnableWindow(ok, !edit_text(hwnd).is_empty());
    }
}

unsafe fn finish_input(hwnd: HWND, ok: bool) {
    if ok {
        let text = edit_text(hwnd);
        if text.is_empty() {
            // 空のままの Enter では閉じない
            return;
        }
        INPUT_TEXT.with(|t| *t.borrow_mut() = text);
    }
    INPUT_RESULT.with(|r| r.set(if ok { 1 } else { 2 }));
}

/// 名前を聞く窓と中の部品を作る（出すのは呼ぶ側）
pub(crate) fn create_input_dialog(owner: HWND, title: &str, initial: &str) -> Option<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(input_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).ok()?,
            hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH((windows::Win32::Graphics::Gdi::COLOR_BTNFACE.0 + 1) as isize as *mut _),
            lpszClassName: INPUT_CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let m = frame::input_metrics(GetDpiForWindow(owner).max(96));
        let mut or = windows::Win32::Foundation::RECT::default();
        let _ = GetWindowRect(owner, &mut or);
        let x = (or.left + or.right - m.width) / 2;
        let y = (or.top + or.bottom - m.height) / 2;
        let t = wide(title);
        let dlg = CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            INPUT_CLASS,
            PCWSTR(t.as_ptr()),
            WS_POPUP | WS_CAPTION | WS_SYSMENU,
            x,
            y,
            m.width,
            m.height,
            Some(owner),
            None,
            Some(instance.into()),
            None,
        )
        .ok()?;
        let font = GetStockObject(DEFAULT_GUI_FONT);
        let init = wide(initial);
        let child = |ex: WINDOW_EX_STYLE, class: PCWSTR, text: PCWSTR, style: u32, r: [i32; 4], id: i32| {
            let c = CreateWindowExW(
                ex,
                class,
                text,
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
                r[0],
                r[1],
                r[2],
                r[3],
                Some(dlg),
                Some(HMENU(id as isize as *mut _)),
                Some(instance.into()),
                None,
            )
            .ok();
            if let Some(c) = c {
                SendMessageW(c, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
            }
        };
        let none = WINDOW_EX_STYLE(0);
        let tab = WS_TABSTOP.0;
        child(none, w!("STATIC"), w!("配置の名前"), 0, [m.margin, m.label_y, m.field_w, m.label_h], ID_LABEL);
        child(WS_EX_CLIENTEDGE, w!("EDIT"), PCWSTR(init.as_ptr()), tab | ES_AUTOHSCROLL as u32, [m.margin, m.edit_y, m.field_w, m.edit_h], ID_EDIT);
        child(none, w!("BUTTON"), w!("OK"), tab | BS_DEFPUSHBUTTON as u32, [m.ok_x, m.button_y, m.button_w, m.button_h], ID_OK);
        child(none, w!("BUTTON"), w!("取り消し"), tab, [m.cancel_x, m.button_y, m.button_w, m.button_h], ID_CANCEL);
        INPUT_RESULT.with(|r| r.set(0));
        INPUT_TEXT.with(|t| t.borrow_mut().clear());
        update_ok(dlg);
        Some(dlg)
    }
}

/// 名前を聞く窓を壊して、クラスの登録を外す
pub(crate) fn destroy_input_dialog(dlg: HWND) {
    unsafe {
        let _ = DestroyWindow(dlg);
        if let Ok(instance) = GetModuleHandleW(None) {
            let _ = UnregisterClassW(INPUT_CLASS, Some(instance.into()));
        }
    }
}

/// 入力が終わった（OK か取り消し）。テスト用
#[cfg(test)]
pub(crate) fn input_finished() -> bool {
    INPUT_RESULT.with(|r| r.get()) != 0
}

/// 1 行の文字を聞く（モーダル）。取り消しなら None
fn ask_text(owner: HWND, title: &str, initial: &str) -> Option<String> {
    let owner = root_of(owner);
    let dlg = create_input_dialog(owner, title, initial)?;
    unsafe {
        let _ = EnableWindow(owner, false);
        let _ = ShowWindow(dlg, SW_SHOW);
        if let Ok(e) = GetDlgItem(Some(dlg), ID_EDIT) {
            let _ = SetFocus(Some(e));
            SendMessageW(e, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
        let mut msg = MSG::default();
        while INPUT_RESULT.with(|r| r.get()) == 0 {
            if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                // WM_QUIT は外のループへ渡す
                PostQuitMessage(msg.wParam.0 as i32);
                break;
            }
            // IME の変換中の Enter と Esc は、キーの番号が VK_PROCESSKEY（0xE5）で届く。
            // 下の VK_RETURN（0x0D）と VK_ESCAPE（0x1B）の判定に当たらないので、変換の確定で窓は閉じない
            if msg.message == WM_KEYDOWN && msg.wParam.0 == 0x0D && IsChild(dlg, msg.hwnd).as_bool() {
                finish_input(dlg, true);
                continue;
            }
            if msg.message == WM_KEYDOWN && msg.wParam.0 == 0x1B && IsChild(dlg, msg.hwnd).as_bool() {
                finish_input(dlg, false);
                continue;
            }
            if !IsDialogMessageW(dlg, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let _ = EnableWindow(owner, true);
        destroy_input_dialog(dlg);
        let _ = SetForegroundWindow(owner);
    }
    let ok = INPUT_RESULT.with(|r| r.get()) == 1;
    let text = INPUT_TEXT.with(|t| t.borrow().clone());
    (ok && !text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_label_shortens_long_tab_lists() {
        let tabs = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let remove = crate::store::op_remove_tab("C");
        assert_eq!(history_label(&remove, &tabs(&["A", "B"])), "「C」を外す前: A、B");
        assert_eq!(history_label(crate::store::OP_RESTORE, &[]), "戻す前: （タブなし）");
        let long = "あ".repeat(15);
        let three = tabs(&[&long, &long, &long]);
        assert_eq!(history_label(crate::store::OP_SWITCH, &three), format!("切り替え前: {long}、{long} ほか 1 枚"));
        let huge = "い".repeat(100);
        let cut = "い".repeat(HISTORY_TABS_CHARS);
        assert_eq!(history_label(crate::store::OP_CLOSE_FLOAT, &tabs(&[&huge, "B"])), format!("別窓を閉じる前: {cut}… ほか 1 枚"));
        // 古い版が保存した名前はそのまま出す
        assert_eq!(history_label("タブを外す", &tabs(&["A"])), "タブを外す: A");
    }

    #[test]
    fn ampersand_is_shown_as_is() {
        let mut b = Builder { strings: Vec::new() };
        unsafe {
            let menu = CreatePopupMenu().unwrap();
            let sub = CreatePopupMenu().unwrap();
            b.item(menu, 1, "A&B", true);
            b.sub(menu, sub, "C&D", true);
            for (i, want) in ["A&&B", "C&&D"].iter().enumerate() {
                let mut buf = [0u16; 32];
                let n = GetMenuStringW(menu, i as u32, Some(&mut buf), MF_BYPOSITION);
                assert_eq!(String::from_utf16_lossy(&buf[..n as usize]), *want);
            }
            let _ = DestroyMenu(menu);
        }
    }
}
