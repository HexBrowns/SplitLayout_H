//! 省略されたタブ（と、保存できないことを知らせる帯）の全文を出すツールチップ（Win32 の tooltip control）
//!
//! 枠ごとに 1 つ作り、並べ直しのたびに矩形と文を入れ直す（前と同じなら何もしない）。
//! `TTF_SUBCLASS` で枠のマウスを拾う。枠が壊れるときとプラグインが外れるときに片付ける。
//! **状態（`App`）を借りている間に呼ばない**（追加と削除は窓へメッセージを送る）。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use windows::core::PWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, ICC_BAR_CLASSES, INITCOMMONCONTROLSEX, TOOLTIPS_CLASSW, TTF_SUBCLASS, TTM_ADDTOOLW, TTM_DELTOOLW,
    TTM_SETMAXTIPWIDTH, TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::host::{h, raw};
use crate::model::Rect;

struct Tip {
    window: isize,
    tools: Vec<(Rect, String)>,
}

thread_local! {
    static TIPS: RefCell<HashMap<isize, Tip>> = RefCell::new(HashMap::new());
    static INITIALIZED: Cell<bool> = const { Cell::new(false) };
}

/// `lpReserved` を含まない大きさ。古い comctl32（マニフェストの無いプロセス。テスト）は全体の大きさを受け付けない
const INFO_SIZE: u32 = std::mem::offset_of!(TTTOOLINFOW, lpReserved) as u32;

fn info(frame: HWND, id: usize) -> TTTOOLINFOW {
    TTTOOLINFOW { cbSize: INFO_SIZE, uFlags: TTF_SUBCLASS, hwnd: frame, uId: id, ..Default::default() }
}

fn create(frame: HWND, max_width: i32) -> Option<HWND> {
    unsafe {
        if !INITIALIZED.with(|c| c.replace(true)) {
            let icc = INITCOMMONCONTROLSEX { dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_BAR_CLASSES };
            let _ = InitCommonControlsEx(&icc);
        }
        let tip = CreateWindowExW(
            WS_EX_TOPMOST,
            TOOLTIPS_CLASSW,
            None,
            WS_POPUP | WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX),
            0,
            0,
            0,
            0,
            Some(frame),
            None,
            None,
            None,
        )
        .ok()?;
        // 幅を決めると、長い文を折り返して全部出す
        SendMessageW(tip, TTM_SETMAXTIPWIDTH, Some(WPARAM(0)), Some(LPARAM(max_width as isize)));
        Some(tip)
    }
}

/// 枠のツールチップを `tools`（枠のクライアント座標の矩形と文）に入れ直す
pub fn sync(frame: HWND, tools: Vec<(Rect, String)>, max_width: i32) {
    if !unsafe { IsWindow(Some(frame)).as_bool() } {
        return;
    }
    let key = raw(frame);
    // 送るメッセージの中から戻ってきても二重に借りないように、取り出してから扱う
    let old = TIPS.with(|t| t.borrow_mut().remove(&key));
    let old = old.filter(|t| unsafe { IsWindow(Some(h(t.window))).as_bool() });
    let (window, old_tools) = match old {
        Some(t) => (h(t.window), t.tools),
        None if tools.is_empty() => return,
        None => match create(frame, max_width) {
            Some(w) => (w, Vec::new()),
            None => {
                tracing::warn!("ツールチップを作れなかった");
                return;
            }
        },
    };
    if old_tools != tools {
        for id in 0..old_tools.len() {
            let ti = info(frame, id + 1);
            unsafe {
                SendMessageW(window, TTM_DELTOOLW, Some(WPARAM(0)), Some(LPARAM(&ti as *const _ as isize)));
            }
        }
        for (id, (r, text)) in tools.iter().enumerate() {
            let mut wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let mut ti = info(frame, id + 1);
            ti.rect = RECT { left: r.l, top: r.t, right: r.r, bottom: r.b };
            ti.lpszText = PWSTR(wide.as_mut_ptr());
            // 文は control が写して持つ
            unsafe {
                SendMessageW(window, TTM_ADDTOOLW, Some(WPARAM(0)), Some(LPARAM(&ti as *const _ as isize)));
            }
        }
    }
    TIPS.with(|t| t.borrow_mut().insert(key, Tip { window: raw(window), tools }));
}

fn destroy_window(window: isize) {
    unsafe {
        if IsWindow(Some(h(window))).as_bool() {
            let _ = DestroyWindow(h(window));
        }
    }
}

/// 枠のツールチップを片付ける（枠が壊れるとき）
pub fn destroy(frame: HWND) {
    if let Some(t) = TIPS.with(|t| t.borrow_mut().remove(&raw(frame))) {
        destroy_window(t.window);
    }
}

/// すべて片付ける（プラグインの Drop）
pub fn destroy_all() {
    let all: Vec<isize> = TIPS.with(|t| t.borrow_mut().drain().map(|(_, v)| v.window).collect());
    for w in all {
        destroy_window(w);
    }
}

/// 枠のツールチップに登録されている数と文（テスト用。数は control に聞く）
#[cfg(test)]
pub fn registered(frame: HWND) -> (usize, Vec<String>) {
    let tip = TIPS.with(|t| t.borrow().get(&raw(frame)).map(|t| (t.window, t.tools.iter().map(|x| x.1.clone()).collect::<Vec<_>>())));
    let Some((window, texts)) = tip else { return (0, Vec::new()) };
    let n = unsafe { SendMessageW(h(window), windows::Win32::UI::Controls::TTM_GETTOOLCOUNT, Some(WPARAM(0)), Some(LPARAM(0))) };
    (n.0 as usize, texts)
}
