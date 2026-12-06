//! 「使い方」の小さな窓。モードを持たないので、開いたまま枠を操作できる。Esc と × で閉じ、もう一度開くと今の窓を前に出す。
//!
//! 子の部品を置かず自分で文字を描く（焦点が窓に残り、Esc がそのまま届く）。所有者はメイン窓。
//! 片付けはプラグインの `Drop`（`destroy`）。

use std::cell::Cell;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::colors;
use crate::frame;
use crate::host::{h, raw};

const CLASS_NAME: PCWSTR = w!("SplitLayout_H_Help");

pub const TEXT: &str = "1. 並べたいパネルを分離します。パネルの右クリック →「ウィンドウ配置」→「ウィンドウを分離」です（1 回だけ。本体が覚えます）\n\
2. 分離した窓のタイトルバーを掴んで、この枠の上へ運びます。出てきたガイドの上で離すと、その向きに分割して入ります（中央はタブにまとめます）\n\
3. 表示中の分離している窓をまとめて入れるときは、区画の右クリック →「分離している窓をすべてこの区画に取り込む」。非表示の窓は「パネルを追加」から 1 つずつ入れます\n\
4. 見出しのタブを掴むと動かせます。枠の外で離すと、本体の分離した窓に戻ります\n\
5. 前のタブの × で外します。見出しの右のボタンは、タブの一覧（収まらないとき）・広げる／戻す・メニューです\n\
6. 区切りはドラッグで動かします。区切りのダブルクリックで半分ずつにします。見出しのダブルクリックで区画を広げる／戻す\n\
7. 見出しの上のホイールで、収まらないタブを送ります\n\
8. ドラッグ中の Esc で取り消します\n\
9. 右クリック →「配置」で、名前を付けて保存・切り替え・名前の変更・並べ替えができます。「直前の配置に戻す」で、切り替えや取り外しの前に戻します。「配置の履歴」では、新しい順の 5 件から選んで戻せます。項目は「何の前の配置か: タブ名」で、同じ配置は 1 件にまとまります\n\
10. 右クリック →「別窓を開く」で、本体の外にも枠を開けます。別窓の × で、中のパネルは本体の分離した窓に戻ります\n\
11. 編集メニューの「次のタブ」「前のタブ」などは、本体の設定でショートカットキーを当てられます\n\
12. 右クリック →「再生中はこの区画を全画面にする」を入れると、再生の間だけ前のタブがモニターいっぱいに出ます。プレビューは分離して区画に入れておきます。停止か Esc で戻ります";

thread_local! {
    static WINDOW: Cell<isize> = const { Cell::new(0) };
}

/// 開いている使い方の窓
pub fn current() -> Option<HWND> {
    let v = WINDOW.with(|c| c.get());
    (v != 0 && unsafe { IsWindow(Some(h(v))).as_bool() }).then(|| h(v))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// 開く。開いていれば前に出す。`owner` はメイン窓
pub fn show(owner: HWND) {
    if let Some(win) = current() {
        bring_up(win);
        return;
    }
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        let Ok(cursor) = LoadCursorW(None, IDC_ARROW) else { return };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(help_proc),
            hInstance: instance.into(),
            hCursor: cursor,
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let dpi = GetDpiForWindow(owner).max(96);
        let m = frame::help_metrics(dpi);
        // 本文の高さを測ってから窓の大きさを決める
        let dc = GetDC(Some(owner));
        let old = SelectObject(dc, frame::font(dpi, false).into());
        let mut text = wide(TEXT);
        let mut r = RECT { left: 0, top: 0, right: m.width, bottom: 0 };
        DrawTextW(dc, &mut text, &mut r, DT_WORDBREAK | DT_CALCRECT | DT_NOPREFIX);
        SelectObject(dc, old);
        ReleaseDC(Some(owner), dc);
        let style = WS_POPUP | WS_CAPTION | WS_SYSMENU;
        let mut outer = RECT { left: 0, top: 0, right: m.width + m.pad * 2, bottom: r.bottom + m.pad * 2 };
        let _ = AdjustWindowRectEx(&mut outer, style, false, WINDOW_EX_STYLE(0));
        let (ww, wh) = (outer.right - outer.left, outer.bottom - outer.top);
        let mut or = RECT::default();
        let _ = GetWindowRect(owner, &mut or);
        let Ok(win) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS_NAME,
            w!("分割レイアウトの使い方"),
            style,
            (or.left + or.right - ww) / 2,
            (or.top + or.bottom - wh) / 2,
            ww,
            wh,
            Some(owner),
            None,
            Some(instance.into()),
            None,
        ) else {
            return;
        };
        WINDOW.with(|c| c.set(raw(win)));
        bring_up(win);
    }
}

fn bring_up(win: HWND) {
    unsafe {
        if cfg!(test) {
            // テストは操作中の画面を奪わない
            let _ = ShowWindow(win, SW_SHOWNA);
        } else {
            let _ = ShowWindow(win, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(win);
        }
    }
}

/// 窓を閉じて、クラスの登録を外す（プラグインの Drop）
pub fn destroy() {
    unsafe {
        if let Some(win) = current() {
            let _ = DestroyWindow(win);
        }
        if let Ok(instance) = GetModuleHandleW(None) {
            let _ = UnregisterClassW(CLASS_NAME, Some(instance.into()));
        }
    }
}

unsafe extern "system" fn help_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    crate::guard::run("help_proc", || help_proc_inner(hwnd, msg, wp, lp)).unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp))
}

unsafe fn help_proc_inner(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_KEYDOWN if wp.0 == 0x1B => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let t = colors::theme();
            let dpi = GetDpiForWindow(hwnd).max(96);
            let m = frame::help_metrics(dpi);
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let brush = CreateSolidBrush(COLORREF(t.body));
            FillRect(dc, &rc, brush);
            let _ = DeleteObject(brush.into());
            let old = SelectObject(dc, frame::font(dpi, false).into());
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(t.text));
            let mut r = RECT { left: m.pad, top: m.pad, right: rc.right - m.pad, bottom: rc.bottom - m.pad };
            let mut text = wide(TEXT);
            DrawTextW(dc, &mut text, &mut r, DT_WORDBREAK | DT_NOPREFIX);
            SelectObject(dc, old);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_NCDESTROY => {
            WINDOW.with(|c| {
                if c.get() == raw(hwnd) {
                    c.set(0);
                }
            });
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
