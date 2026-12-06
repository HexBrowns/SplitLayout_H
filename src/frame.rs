//! 枠の窓（主の枠と別窓）: 見出し・タブ・区切りの描画とマウス
//!
//! 主の枠は `register_window_client` に渡す（本体が `WS_CHILD` を付けてエリアに置く）。
//! 別窓はプラグインが作る最上位の窓で、所有者はメイン窓。
//! はめ込んだ本体の窓は区画の中身の矩形に置かれ、`WS_CLIPCHILDREN` でその上には描かない。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::{self, with_app, Mouse};
use crate::colors;
use crate::drag::{self, Source};
use crate::host::{h, raw};
use crate::menu;
use crate::model::{self, Layout, Node, Rect};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameKind {
    Main,
    Float,
}

const CLASS_NAME: PCWSTR = w!("SplitLayout_H_Frame");

/// 画素の数（96dpi での値を窓の DPI に合わせる）
#[derive(Clone, Copy, Debug)]
pub struct Metrics {
    pub dpi: u32,
    pub header: i32,
    /// 区画の間の隙間（区切り）。はめ込んだ子窓の上は枠がマウスを受けないので、隙間の幅が掴める幅になる
    pub gap: i32,
    /// 区切りの当たり判定を、隙間の外へ広げる幅（見出しや案内文の側）
    pub grip: i32,
    pub guide: i32,
    pub tab_pad: i32,
    /// タブの幅の下限
    pub tab_min: i32,
    /// 見出しのボタン（タブの × を含む）の当たり判定の幅
    pub button: i32,
    /// ボタンの印の大きさ
    pub icon: i32,
    /// 線の太さ
    pub line: i32,
    /// 前のタブの上の線の太さ
    pub accent_line: i32,
    /// 案内文と帯の余白
    pub body_pad: i32,
    /// 保存できないことを知らせる帯の高さ
    pub banner: i32,
    /// ツールチップの幅（超える文は折り返す）
    pub tip_width: i32,
}

/// 使い方の窓の画素の数
#[derive(Clone, Copy, Debug)]
pub struct HelpMetrics {
    /// 本文の幅
    pub width: i32,
    pub pad: i32,
}

/// 名前を聞く窓の画素の数
#[derive(Clone, Copy, Debug)]
pub struct InputMetrics {
    pub width: i32,
    pub height: i32,
    pub margin: i32,
    pub field_w: i32,
    pub label_y: i32,
    pub label_h: i32,
    pub edit_y: i32,
    pub edit_h: i32,
    pub button_y: i32,
    pub button_w: i32,
    pub button_h: i32,
    pub ok_x: i32,
    pub cancel_x: i32,
}

#[derive(Clone, Debug)]
pub struct TabBox {
    pub pane: u64,
    pub index: usize,
    /// 配置での鍵
    pub key: String,
    /// 出す名前
    pub label: String,
    pub rect: Rect,
    /// 名前の右端（その右は × の場所）
    pub text_r: i32,
    /// 名前が全部は出ていない（ツールチップを出す）
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ButtonKind {
    /// 前のタブの ×（その鍵を外す）
    Close(String),
    /// 区画の全タブの一覧（収まらないときだけ）
    TabList,
    /// 区画を広げる／戻す
    Maximize,
    /// 右クリックと同じメニュー
    Menu,
}

/// 見出しのボタン
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ButtonBox {
    pub pane: u64,
    pub kind: ButtonKind,
    pub rect: Rect,
}

thread_local! {
    /// (DPI, 斜体) ごとのフォント
    static FONTS: RefCell<HashMap<(u32, bool), isize>> = RefCell::new(HashMap::new());
    /// 測ったタブの文字の幅（DPI ごと、文字列ごと）。並べ直しのたびに測り直さない
    static TEXT_WIDTHS: RefCell<HashMap<u32, HashMap<String, i32>>> = RefCell::new(HashMap::new());
    /// 直前の押下がボタンの上だった（続くダブルクリックは、もう 1 回の押下として扱う）
    static PRESSED_BUTTON: Cell<bool> = const { Cell::new(false) };
    /// ドラッグ中の Esc を見るタイマーを掛けた枠
    static DRAG_TIMER: Cell<isize> = const { Cell::new(0) };
    /// ドラッグの間だけ焦点を借りた枠と、元の焦点（0 はどこにも無かった）
    static DRAG_FOCUS: Cell<Option<(isize, isize)>> = const { Cell::new(None) };
}

fn scale(v: i32, dpi: u32) -> i32 {
    (v * dpi as i32 + 48) / 96
}

pub fn metrics(hwnd: HWND) -> Metrics {
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    Metrics {
        dpi,
        header: scale(24, dpi),
        gap: scale(8, dpi),
        grip: scale(2, dpi),
        guide: scale(36, dpi),
        tab_pad: scale(10, dpi),
        tab_min: scale(64, dpi),
        button: scale(24, dpi),
        icon: scale(10, dpi),
        line: scale(1, dpi).max(1),
        accent_line: scale(2, dpi),
        body_pad: scale(8, dpi),
        banner: scale(24, dpi),
        tip_width: scale(420, dpi),
    }
}

pub fn help_metrics(dpi: u32) -> HelpMetrics {
    HelpMetrics { width: scale(520, dpi), pad: scale(14, dpi) }
}

pub fn input_metrics(dpi: u32) -> InputMetrics {
    let s = |v| scale(v, dpi);
    InputMetrics {
        width: s(360),
        height: s(150),
        margin: s(12),
        field_w: s(320),
        label_y: s(10),
        label_h: s(18),
        edit_y: s(32),
        edit_h: s(24),
        button_y: s(68),
        button_w: s(84),
        button_h: s(28),
        ok_x: s(156),
        cancel_x: s(248),
    }
}

pub fn client_rect(hwnd: HWND) -> Rect {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    Rect::new(rc.left, rc.top, rc.right, rc.bottom)
}

/// 本体のフォント（`colors::font_choice`）。DPI と斜体ごとに 1 回作る
pub(crate) fn font(dpi: u32, italic: bool) -> HFONT {
    FONTS.with(|f| {
        let mut map = f.borrow_mut();
        let v = *map.entry((dpi, italic)).or_insert_with(|| {
            let choice = colors::font_choice();
            let face: Vec<u16> = choice.name.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                CreateFontW(
                    -scale(choice.size, dpi),
                    0,
                    0,
                    0,
                    FW_NORMAL.0 as i32,
                    italic as u32,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    0,
                    PCWSTR(face.as_ptr()),
                )
                .0 as isize
            }
        });
        HFONT(v as *mut _)
    })
}

/// 覚えておく文字の幅の上限（超えたら測り直す）
const TEXT_WIDTHS_MAX: usize = 1024;

pub fn delete_fonts() {
    TEXT_WIDTHS.with(|c| c.borrow_mut().clear());
    FONTS.with(|f| {
        for (_, v) in f.borrow_mut().drain() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(v as *mut _));
            }
        }
    });
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// 下端の帯を除いた、区画を並べる矩形
pub fn pane_area(client: Rect, banner: i32) -> Rect {
    Rect::new(client.l, client.t, client.r, (client.b - banner).max(client.t))
}

/// 1 枚のタブの寸法
struct Item {
    key: String,
    label: String,
    text_w: i32,
    natural: i32,
    /// 縮めたときの下限
    min_w: i32,
}

/// 収まらないときは、幅を縮める（下限は `min_w`。文字は省略記号で切る）
fn shrink(items: &[Item], avail: i32) -> Vec<i32> {
    let n = items.len() as i32;
    let natural: i32 = items.iter().map(|i| i.natural).sum();
    items
        .iter()
        .map(|i| {
            if natural + n > avail && natural > 0 {
                let budget = (avail - n).max(0);
                ((i.natural as i64 * budget as i64 / natural as i64) as i32).max(i.min_w).min(i.natural)
            } else {
                i.natural
            }
        })
        .collect()
}

/// タブと見出しのボタンの矩形（タブは文字の幅で決める）。見出しの外にあるタブは載せない。
/// 見出しの右端から、メニュー、広げる／戻す、（タブが収まらないときだけ）タブの一覧を置く。
/// どれも置いた後にタブの場所（ボタン 1 つ分以上）が残る見出しにだけ置く（狭い区画はタブを押せる方を取る）
pub fn compute_tabs(
    hwnd: HWND,
    root: &Node,
    layout: &Layout,
    m: &Metrics,
    labels: &HashMap<String, String>,
    scroll: &mut HashMap<u64, (i32, usize)>,
) -> (Vec<TabBox>, Vec<ButtonBox>) {
    let mut out = Vec::new();
    let mut buttons = Vec::new();
    unsafe {
        let dc = GetDC(Some(hwnd));
        let upright = font(m.dpi, false);
        let italic = font(m.dpi, true);
        let old = SelectObject(dc, upright.into());
        for pb in layout.panes.iter().filter(|p| p.visible) {
            let Some(pane) = root.pane(pb.id) else { continue };
            // 文字どおりの幅（斜体の灰色のタブも切れないように、大きい方）
            let text_w = |s: &str| {
                if let Some(w) = TEXT_WIDTHS.with(|c| c.borrow().get(&m.dpi).and_then(|map| map.get(s).copied())) {
                    return w;
                }
                let text = wide(s);
                let width = |f: HFONT| {
                    SelectObject(dc, f.into());
                    let mut size = SIZE::default();
                    let _ = GetTextExtentPoint32W(dc, &text, &mut size);
                    size.cx
                };
                let w = width(italic).max(width(upright));
                TEXT_WIDTHS.with(|c| {
                    let mut c = c.borrow_mut();
                    let map = c.entry(m.dpi).or_default();
                    if map.len() >= TEXT_WIDTHS_MAX {
                        map.clear();
                    }
                    map.insert(s.to_string(), w);
                });
                w
            };
            // どのタブも × の場所を取っておく（選んでも幅が動かないように）
            let items: Vec<Item> = pane
                .tabs
                .iter()
                .map(|t| {
                    let label = labels.get(t).cloned().unwrap_or_else(|| t.clone());
                    let w = text_w(&label);
                    let natural = (w + m.tab_pad + m.button).max(m.tab_min);
                    // 縮めても、名前の先頭 4 文字は見せる（5 文字目以降は省略記号）
                    let min_w = if label.chars().count() > 4 {
                        let head: String = label.chars().take(4).chain(std::iter::once('…')).collect();
                        (text_w(&head) + m.tab_pad + m.button).max(m.tab_min).min(natural)
                    } else {
                        natural
                    };
                    Item { key: t.clone(), label, text_w: w, natural, min_w }
                })
                .collect();
            let hd = pb.header;
            let mut right = hd.r;
            let mut push = |kind: ButtonKind, right: &mut i32| {
                if *right - hd.l >= m.button * 2 {
                    let r = Rect::new(*right - m.button, hd.t, *right, hd.b);
                    *right = r.l;
                    buttons.push(ButtonBox { pane: pb.id, kind, rect: r });
                }
            };
            push(ButtonKind::Menu, &mut right);
            push(ButtonKind::Maximize, &mut right);
            let mut widths = shrink(&items, right - hd.l);
            // 縮めても収まらないときは、一覧のボタンを出して、横にスクロールできるようにする（見出しの上のホイール）
            if widths.iter().map(|w| w + 1).sum::<i32>() > right - hd.l && right - hd.l >= m.button * 2 {
                push(ButtonKind::TabList, &mut right);
                widths = shrink(&items, right - hd.l);
            }
            // 送り量は区画ごとに覚える。選んでいるタブが変わったときだけ、そのタブが見える所まで最小限に送る
            // （左右どちらへ進めても端のタブに届く）
            let avail = (right - hd.l).max(0);
            let total: i32 = widths.iter().map(|w| w + 1).sum();
            let max_shift = (total - avail).max(0);
            let (mut shift, last_active) = scroll.get(&pb.id).copied().unwrap_or((0, pane.active));
            if last_active != pane.active {
                let left: i32 = widths.iter().take(pane.active).map(|w| w + 1).sum();
                let end = left + widths.get(pane.active).copied().unwrap_or(0);
                if left < shift {
                    shift = left;
                } else if end > shift + avail {
                    shift = end - avail;
                }
            }
            shift = shift.clamp(0, max_shift);
            scroll.insert(pb.id, (shift, pane.active));
            let mut x = hd.l - shift;
            for (i, (item, wdt)) in items.into_iter().zip(widths).enumerate() {
                let r_edge = x + wdt;
                if r_edge.min(right) > x.max(hd.l) {
                    let r = Rect::new(x.max(hd.l), hd.t, r_edge.min(right), hd.b);
                    let text_r = r.r.min(r_edge - m.button).max(r.l);
                    let truncated = item.text_w > (text_r - r.l - m.tab_pad).max(0);
                    // × は、右端まで見えている前のタブに出す
                    if i == pane.active && r_edge <= right && r.w() > m.button * 2 {
                        let close = Rect::new(r.r - m.button, r.t, r.r, r.b);
                        buttons.push(ButtonBox { pane: pb.id, kind: ButtonKind::Close(item.key.clone()), rect: close });
                    }
                    out.push(TabBox { pane: pb.id, index: i, key: item.key, label: item.label, rect: r, text_r, truncated });
                }
                x += wdt + 1;
            }
        }
        SelectObject(dc, old);
        ReleaseDC(Some(hwnd), dc);
    }
    (out, buttons)
}

// ---- 窓を作る ----

fn register_class() -> Option<windows::Win32::Foundation::HINSTANCE> {
    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(frame_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).ok()?,
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        Some(instance.into())
    }
}

pub fn unregister_class() {
    unsafe {
        if let Ok(instance) = GetModuleHandleW(None) {
            let _ = UnregisterClassW(CLASS_NAME, Some(instance.into()));
        }
    }
}

/// 主の枠（`register_window_client` に渡す）
pub fn create_main(name: &str) -> Option<HWND> {
    let instance = register_class()?;
    let title: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS_NAME,
            PCWSTR(title.as_ptr()),
            WS_POPUP | WS_CLIPCHILDREN,
            0,
            0,
            640,
            480,
            None,
            None,
            Some(instance),
            None,
        )
        .ok()
    }
}

/// 別窓（所有者はメイン窓）
pub fn create_float(owner: HWND, r: [i32; 4]) -> Option<HWND> {
    let instance = register_class()?;
    let n = app::with_app(|a| a.frames.iter().filter(|f| f.kind == FrameKind::Float).count()).unwrap_or(0) + 1;
    let title: Vec<u16> = format!("分割レイアウト（別窓 {n}）").encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        // タスクバーにボタンを持たせる。持たないと、所有者のある窓は最小化で画面の左下（時計の上）に小さな帯として残る
        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            CLASS_NAME,
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            r[0],
            r[1],
            r[2],
            r[3],
            Some(owner),
            None,
            Some(instance),
            None,
        )
        .ok()?;
        // アイコンは本体のもの（タスクバーと Alt+Tab に出る）
        for (kind, idx) in [(ICON_BIG, GCLP_HICON), (ICON_SMALL, GCLP_HICONSM)] {
            let icon = SendMessageW(owner, WM_GETICON, Some(WPARAM(kind as usize)), Some(LPARAM(0))).0;
            let icon = if icon != 0 { icon } else { GetClassLongPtrW(owner, idx) as isize };
            if icon != 0 {
                SendMessageW(hwnd, WM_SETICON, Some(WPARAM(kind as usize)), Some(LPARAM(icon)));
            }
        }
        Some(hwnd)
    }
}

// ---- 窓の手続き ----

fn lparam_point(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32)
}

fn to_screen(hwnd: HWND, x: i32, y: i32) -> POINT {
    let mut p = POINT { x, y };
    unsafe {
        let _ = ClientToScreen(hwnd, &mut p);
    }
    p
}

unsafe extern "system" fn frame_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    crate::guard::run("frame_proc", || frame_proc_inner(hwnd, msg, wp, lp)).unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp))
}

unsafe fn frame_proc_inner(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_SIZE => {
            app::relayout(hwnd);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            paint(hwnd);
            LRESULT(0)
        }
        WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == HTCLIENT => {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = ScreenToClient(hwnd, &mut pt);
            let axis = with_app(|app| {
                let f = app.frame(raw(hwnd))?;
                if button_at(f, pt.x, pt.y).is_some() {
                    return None;
                }
                let m = metrics(hwnd);
                f.layout.splitter_at(pt.x, pt.y, m.grip).map(|s| s.axis)
            })
            .flatten();
            match axis {
                Some(model::Axis::Horizontal) => {
                    SetCursor(LoadCursorW(None, IDC_SIZEWE).ok());
                    LRESULT(1)
                }
                Some(model::Axis::Vertical) => {
                    SetCursor(LoadCursorW(None, IDC_SIZENS).ok());
                    LRESULT(1)
                }
                None => DefWindowProcW(hwnd, msg, wp, lp),
            }
        }
        WM_LBUTTONDOWN => {
            let (x, y) = lparam_point(lp);
            lbutton_down(hwnd, x, y);
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let (x, y) = lparam_point(lp);
            double_click(hwnd, x, y);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = lparam_point(lp);
            mouse_move(hwnd, x, y);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = lparam_point(lp);
            lbutton_up(hwnd, x, y);
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            mouse_leave(hwnd);
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            cancel_mouse();
            LRESULT(0)
        }
        // ドラッグの間は枠が焦点を持つので、Esc はここで受けて本体のパネルへ渡さない
        WM_KEYDOWN if wp.0 == VK_ESC && escape_key_down() => LRESULT(0),
        // 離すまで焦点を持ち、離した合図も本体のパネルへ渡さない
        WM_KEYUP if wp.0 == VK_ESC && !dragging() => {
            restore_focus();
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            // ほかへ移った焦点は、後から奪い返さない
            DRAG_FOCUS.with(|c| {
                if c.get().is_some_and(|v| v.0 == raw(hwnd)) {
                    c.set(None);
                }
            });
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_MOUSEWHEEL => {
            // 見出しの上のホイールでタブ列を横に送る（収まらないとき）。見出しの外なら何もしない
            let delta = ((wp.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            let mut pt = POINT { x: (lp.0 & 0xFFFF) as u16 as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32 };
            let _ = unsafe { windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt) };
            if app::scroll_tabs(hwnd, pt.x, pt.y, delta) {
                LRESULT(0)
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
            }
        }
        WM_RBUTTONUP => {
            let (x, y) = lparam_point(lp);
            with_app(|app| remember_pane(app, raw(hwnd), x, y));
            menu::show(hwnd, x, y);
            LRESULT(0)
        }
        WM_SHOWWINDOW if lp.0 == 0 => {
            // 本体の「表示」で枠を消したら中身を本体の分離の窓に戻し、出したらはめ込み直す
            if wp.0 == 0 {
                app::release_frame(raw(hwnd));
            } else {
                app::post_scan();
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_EXITSIZEMOVE => {
            app::save();
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let r = &*(lp.0 as *const RECT);
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            app::relayout(hwnd);
            LRESULT(0)
        }
        WM_CLOSE => {
            let is_float = with_app(|a| a.frame(raw(hwnd)).map(|f| f.kind == FrameKind::Float)).flatten().unwrap_or(false);
            if is_float {
                app::close_float(raw(hwnd));
                LRESULT(0)
            } else {
                DefWindowProcW(hwnd, msg, wp, lp)
            }
        }
        WM_DESTROY => {
            crate::tooltip::destroy(hwnd);
            let kind = with_app(|a| a.frame(raw(hwnd)).map(|f| f.kind)).flatten();
            match kind {
                Some(FrameKind::Main) => app::release_all(false),
                Some(FrameKind::Float) => app::release_frame(raw(hwnd)),
                None => {}
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == app::TIMER_DRAG => {
            drag_tick();
            LRESULT(0)
        }
        app::WM_APP_RELAYOUT => {
            app::relayout(hwnd);
            LRESULT(0)
        }
        app::WM_APP_RESTORE => {
            app::restore_previous();
            LRESULT(0)
        }
        app::WM_APP_EDIT_STATE => {
            crate::fullscreen::edit_state_changed();
            LRESULT(0)
        }
        app::WM_APP_FS_ESC => {
            crate::fullscreen::escape_posted(wp.0 as isize);
            LRESULT(0)
        }
        app::WM_APP_PANE_OP => {
            if let Some(op) = app::PaneOp::ALL.get(wp.0) {
                app::pane_op(*op);
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == app::TIMER_RESUME => {
            app::resume();
            LRESULT(0)
        }
        WM_TIMER if wp.0 == app::TIMER_UNCLOAK => {
            let _ = KillTimer(Some(hwnd), app::TIMER_UNCLOAK);
            app::scan(true);
            let _ = SetTimer(Some(hwnd), app::TIMER_LIVE_TABS, app::LIVE_TABS_AFTER_MS, None);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == app::TIMER_LIVE_TABS => {
            let _ = KillTimer(Some(hwnd), app::TIMER_LIVE_TABS);
            app::prefer_live_tabs();
            LRESULT(0)
        }
        app::WM_APP_SCAN => {
            app::scan(false);
            LRESULT(0)
        }
        app::WM_APP_PANEL_GONE => {
            app::panel_gone(wp.0 as isize);
            LRESULT(0)
        }
        app::WM_APP_REFRESH_PANEL => {
            app::refresh_for_panel(wp.0 as isize);
            LRESULT(0)
        }
        app::WM_APP_FLOAT_DROP => {
            app::float_drop(wp.0 as isize);
            LRESULT(0)
        }
        crate::check::WM_APP_CHECK => {
            crate::check::run_check();
            LRESULT(0)
        }
        app::WM_APP_FRONT => {
            app::handle_front_requests();
            LRESULT(0)
        }
        app::WM_APP_SWITCH => {
            app::switch_to(wp.0);
            LRESULT(0)
        }
        app::WM_APP_OPEN_FLOAT => {
            app::open_saved_or_new_float(wp.0 != 0);
            LRESULT(0)
        }
        app::WM_APP_GATHER => {
            crate::gather::gather_own();
            LRESULT(0)
        }
        app::WM_APP_FRONT_KEY => {
            crate::gather::handle_front_key(lp);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

// ---- マウス ----

const VK_ESC: usize = 0x1B;

/// ドラッグの Esc を受けるために、焦点を枠へ移す。**状態を借りている間に呼ばない**
fn grab_focus(hwnd: HWND) {
    let prev = unsafe { GetFocus() };
    if prev == hwnd {
        return;
    }
    unsafe {
        let _ = SetFocus(Some(hwnd));
    }
    if unsafe { GetFocus() } == hwnd {
        DRAG_FOCUS.with(|c| c.set(Some((raw(hwnd), raw(prev)))));
    }
}

/// 借りた焦点を元へ戻す（その間にほかへ移っていたら何もしない）。**状態を借りている間に呼ばない**
fn restore_focus() {
    let Some((frame, prev)) = DRAG_FOCUS.with(|c| c.take()) else { return };
    unsafe {
        if GetFocus() != h(frame) {
            return;
        }
        if prev == 0 {
            let _ = SetFocus(None);
        } else if IsWindow(Some(h(prev))).as_bool() {
            let _ = SetFocus(Some(h(prev)));
        }
    }
}

/// タブか区切りを押している・運んでいる
fn dragging() -> bool {
    with_app(|a| match &a.mouse {
        Mouse::Splitter { .. } | Mouse::TabPress { .. } => true,
        Mouse::Dragging(s) => matches!(s.source, Source::Tab { .. }),
        _ => false,
    })
    .unwrap_or(false)
}

/// 枠に届いた Esc。取り消すものがあれば取り消して真。押し続けの繰り返しも、焦点を借りている間はここで止める
fn escape_key_down() -> bool {
    let busy = with_app(|a| match &a.mouse {
        Mouse::None => false,
        Mouse::Dragging(s) => matches!(s.source, Source::Tab { .. }),
        _ => true,
    })
    .unwrap_or(false);
    if !busy {
        return DRAG_FOCUS.with(|c| c.get()).is_some();
    }
    cancel_drag();
    unsafe {
        let _ = ReleaseCapture();
    }
    true
}

/// 焦点を移せなかったドラッグの Esc は、キーの状態で見る。焦点が枠にある間は `WM_KEYDOWN` だけで受ける
fn polled_esc(hwnd: HWND) -> bool {
    unsafe { GetFocus() != hwnd && esc_down() }
}

/// ドラッグ中の Esc（キーの状態）
#[cfg(not(test))]
pub(crate) fn esc_down() -> bool {
    unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x1B) < 0 }
}

#[cfg(test)]
thread_local! {
    static TEST_ESC: Cell<bool> = const { Cell::new(false) };
}

/// テストは実際のキーを読まない（テストの間の操作に左右されないように）
#[cfg(test)]
pub(crate) fn esc_down() -> bool {
    TEST_ESC.with(|c| c.get())
}

#[cfg(test)]
pub fn set_test_esc(down: bool) {
    TEST_ESC.with(|c| c.set(down));
}

fn start_drag_timer(hwnd: HWND) {
    stop_drag_timer();
    unsafe {
        let _ = SetTimer(Some(hwnd), app::TIMER_DRAG, app::DRAG_POLL_MS, None);
    }
    DRAG_TIMER.with(|c| c.set(raw(hwnd)));
}

fn stop_drag_timer() {
    let v = DRAG_TIMER.with(|c| c.replace(0));
    if v != 0 {
        unsafe {
            let _ = KillTimer(Some(h(v)), app::TIMER_DRAG);
        }
    }
}

/// ドラッグ中の見回りのタイマーが掛かっている（テスト用）
#[cfg(test)]
pub fn drag_timer_running() -> bool {
    DRAG_TIMER.with(|c| c.get()) != 0
}

/// タブと区切りのドラッグ中の見回り: Esc なら取り消す（マウスを動かさなくても効くように）
fn drag_tick() {
    let busy = with_app(|a| match &a.mouse {
        Mouse::Splitter { .. } | Mouse::TabPress { .. } => true,
        Mouse::Dragging(s) => matches!(s.source, Source::Tab { .. }),
        _ => false,
    })
    .unwrap_or(true);
    if !busy {
        stop_drag_timer();
    } else if polled_esc(h(DRAG_TIMER.with(|c| c.get()))) {
        cancel_mouse();
        unsafe {
            let _ = ReleaseCapture();
        }
    }
}

fn button_at(f: &app::Frame, x: i32, y: i32) -> Option<ButtonBox> {
    f.buttons.iter().find(|b| b.rect.contains(x, y)).cloned()
}

/// 押した区画を覚える（編集メニューの区画の操作の対象）
fn remember_pane(app: &mut app::App, frame: isize, x: i32, y: i32) {
    if let Some(id) = app.frame(frame).and_then(|f| f.layout.pane_at(x, y)).map(|p| p.id) {
        app.last_pane = Some((frame, id));
    }
}

enum Press {
    None,
    Button,
    Splitter,
    Tab(Option<isize>),
}

fn lbutton_down(hwnd: HWND, x: i32, y: i32) {
    let key = raw(hwnd);
    PRESSED_BUTTON.with(|c| c.set(false));
    let press = with_app(|app| {
        if !matches!(app.mouse, Mouse::None) {
            return Press::None;
        }
        remember_pane(app, key, x, y);
        let m = metrics(hwnd);
        let Some(f) = app.frame(key) else { return Press::None };
        // ボタンは、区切りの当たり判定の広がりより先に見る
        if let Some(button) = button_at(f, x, y) {
            app.mouse = Mouse::ButtonPress { frame: key, button };
            return Press::Button;
        }
        if let Some(sp) = f.layout.splitter_at(x, y, m.grip) {
            let span = match sp.axis {
                model::Axis::Horizontal => sp.span.w(),
                model::Axis::Vertical => sp.span.h(),
            };
            app.mouse = Mouse::Splitter { frame: key, id: sp.id, span, original: f.root.clone() };
            return Press::Splitter;
        }
        let Some(tab) = f.tabs.iter().find(|t| t.rect.contains(x, y)).cloned() else { return Press::None };
        app.user_touched = true;
        if let Some(f) = app.frame_mut(key) {
            f.root.set_active(tab.pane, tab.index);
        }
        let panel = app.embedded_by_key(&tab.key).map(|e| e.hwnd);
        app.mouse = Mouse::TabPress { pane: tab.pane, key: tab.key, start: to_screen(hwnd, x, y) };
        Press::Tab(panel)
    })
    .unwrap_or(Press::None);
    match press {
        Press::None => {}
        Press::Button => {
            PRESSED_BUTTON.with(|c| c.set(true));
            unsafe {
                SetCapture(hwnd);
            }
        }
        Press::Splitter => {
            unsafe {
                SetCapture(hwnd);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            grab_focus(hwnd);
            start_drag_timer(hwnd);
        }
        Press::Tab(panel) => {
            unsafe {
                SetCapture(hwnd);
            }
            start_drag_timer(hwnd);
            app::relayout(hwnd);
            if let Some(p) = panel {
                crate::host::activate_panel(h(p));
            }
        }
    }
}

/// ダブルクリック: 区切りは半分ずつ、見出しは区画を広げる／戻す。ボタンの上は、もう 1 回の押下
fn double_click(hwnd: HWND, x: i32, y: i32) {
    let key = raw(hwnd);
    let on_button = PRESSED_BUTTON.with(|c| c.get())
        || with_app(|a| a.frame(key).is_some_and(|f| button_at(f, x, y).is_some())).unwrap_or(false);
    if on_button {
        lbutton_down(hwnd, x, y);
        return;
    }
    let halved = with_app(|app| {
        if !matches!(app.mouse, Mouse::None) {
            return false;
        }
        let m = metrics(hwnd);
        let Some(f) = app.frame_mut(key) else { return false };
        let Some(sp) = f.layout.splitter_at(x, y, m.grip).copied() else { return false };
        let span = match sp.axis {
            model::Axis::Horizontal => sp.span.w(),
            model::Axis::Vertical => sp.span.h(),
        };
        f.root.set_ratio_keeping(sp.id, 0.5, span, m.gap);
        app.user_touched = true;
        app.save();
        true
    })
    .unwrap_or(false);
    if halved {
        app::relayout(hwnd);
    } else {
        toggle_maximize_at(hwnd, x, y);
    }
}

fn mouse_move(hwnd: HWND, x: i32, y: i32) {
    if polled_esc(hwnd) {
        let busy = with_app(|a| !matches!(a.mouse, Mouse::None)).unwrap_or(false);
        if busy {
            cancel_mouse();
            unsafe {
                let _ = ReleaseCapture();
            }
            return;
        }
    }
    let key = raw(hwnd);
    let screen = to_screen(hwnd, x, y);
    enum Next {
        Nothing,
        Relayout,
        StartDrag,
        Drag,
        Hover { changed: bool, over: bool },
    }
    let next = with_app(|app| {
        let m = metrics(hwnd);
        match &app.mouse {
            Mouse::None => {
                let f = app.frame(key)?;
                let over = match button_at(f, x, y) {
                    Some(_) => None,
                    None => f.layout.splitter_at(x, y, m.grip).map(|s| (key, s.id)),
                };
                let changed = app.hover_splitter != over;
                app.hover_splitter = over;
                Some(Next::Hover { changed, over: over.is_some() })
            }
            Mouse::Splitter { frame, id, span, original } if *frame == key => {
                let (id, span) = (*id, *span);
                let mut root = original.clone();
                let f = app.frames.iter_mut().find(|f| f.hwnd == key)?;
                let sp = *f.layout.splitters.iter().find(|s| s.id == id)?;
                // 始めたときの木から計算し直す（区切りに接していない区画の幅を保つ）
                root.set_ratio_keeping(id, model::ratio_at(&sp, x, y, m.gap), span, m.gap);
                f.root = root;
                app.user_touched = true;
                Some(Next::Relayout)
            }
            Mouse::TabPress { start, pane, key: tab_key, .. } => {
                let (dx, dy) = unsafe { (GetSystemMetrics(SM_CXDRAG), GetSystemMetrics(SM_CYDRAG)) };
                if (screen.x - start.x).abs() > dx || (screen.y - start.y).abs() > dy {
                    let s = drag::Session::new(Source::Tab { key: tab_key.clone(), pane: *pane });
                    app.mouse = Mouse::Dragging(s);
                    Some(Next::StartDrag)
                } else {
                    Some(Next::Nothing)
                }
            }
            Mouse::Dragging(_) => Some(Next::Drag),
            _ => Some(Next::Nothing),
        }
    })
    .flatten()
    .unwrap_or(Next::Nothing);
    match next {
        Next::Nothing => {}
        Next::Relayout => app::relayout(hwnd),
        Next::StartDrag => {
            grab_focus(hwnd);
            drag::update(screen);
        }
        Next::Drag => drag::update(screen),
        Next::Hover { changed, over } => unsafe {
            if over {
                // 子窓の上や枠の外へ出たら色を戻す
                let mut t = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut t);
            }
            if changed {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        },
    }
}

fn mouse_leave(hwnd: HWND) {
    let changed = with_app(|app| {
        if app.hover_splitter.is_some_and(|(f, _)| f == raw(hwnd)) {
            app.hover_splitter = None;
            true
        } else {
            false
        }
    })
    .unwrap_or(false);
    if changed {
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

fn lbutton_up(hwnd: HWND, x: i32, y: i32) {
    let screen = to_screen(hwnd, x, y);
    stop_drag_timer();
    let prev = with_app(|app| std::mem::replace(&mut app.mouse, Mouse::None)).unwrap_or(Mouse::None);
    unsafe {
        let _ = ReleaseCapture();
    }
    match prev {
        Mouse::Splitter { .. } => {
            restore_focus();
            app::save();
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        Mouse::ButtonPress { frame, button } if frame == raw(hwnd) => {
            // 同じボタンの上で離したときだけ働く
            let hit = with_app(|a| a.frame(frame).and_then(|f| button_at(f, x, y))).flatten();
            if let Some(hit) = hit.filter(|b| b.pane == button.pane && b.kind == button.kind) {
                press_button(hwnd, hit);
            }
        }
        Mouse::Dragging(s) if matches!(s.source, Source::Tab { .. }) => {
            drag::commit_tab(s, screen);
            restore_focus();
        }
        Mouse::Dragging(s) => {
            // 分離の窓のドラッグは本体の移動の処理が受け持つ。ここに来たら戻しておく
            with_app(|app| app.mouse = Mouse::Dragging(s));
        }
        _ => {}
    }
}

fn press_button(hwnd: HWND, button: ButtonBox) {
    match button.kind {
        ButtonKind::Close(key) => {
            with_app(|a| a.user_touched = true);
            app::remove_key(&key, None);
        }
        ButtonKind::TabList => menu::show_tab_list(hwnd, button.pane, button.rect.l, button.rect.b),
        ButtonKind::Maximize => toggle_maximize(hwnd, button.pane),
        // メニューの区画は、ボタンのある見出しの区画になる
        ButtonKind::Menu => menu::show(hwnd, button.rect.l, button.rect.b - 1),
    }
}

/// マウスの操作を取り消し（Esc・キャプチャを失った）、借りた焦点を戻す
pub(crate) fn cancel_mouse() {
    if cancel_drag() {
        restore_focus();
    }
}

/// マウスの操作を取り消す。区切りは始めたときの木へ戻す。タブか区切りのドラッグを取り消したら真
fn cancel_drag() -> bool {
    stop_drag_timer();
    let (had_tab_drag, restored) = with_app(|app| match std::mem::replace(&mut app.mouse, Mouse::None) {
        Mouse::Splitter { frame, original, .. } => {
            if let Some(f) = app.frame_mut(frame) {
                f.root = original;
            }
            (false, Some(frame))
        }
        Mouse::TabPress { .. } | Mouse::ButtonPress { .. } => (false, None),
        Mouse::Dragging(s) if matches!(s.source, Source::Tab { .. }) => (true, None),
        other => {
            app.mouse = other;
            (false, None)
        }
    })
    .unwrap_or((false, None));
    if had_tab_drag {
        drag::hide_overlay();
    }
    if let Some(f) = restored {
        app::relayout(h(f));
    }
    had_tab_drag || restored.is_some()
}

fn toggle_maximize_at(hwnd: HWND, x: i32, y: i32) {
    let changed = with_app(|app| {
        let f = app.frame_mut(raw(hwnd))?;
        let pb = f.layout.pane_at(x, y)?;
        if !pb.header.contains(x, y) {
            return None;
        }
        let id = pb.id;
        f.maximized = if f.maximized == Some(id) { None } else { Some(id) };
        Some(())
    })
    .flatten()
    .is_some();
    if changed {
        app::relayout(hwnd);
    }
}

pub fn toggle_maximize(hwnd: HWND, pane: u64) {
    with_app(|app| {
        if let Some(f) = app.frame_mut(raw(hwnd)) {
            f.maximized = if f.maximized == Some(pane) { None } else { Some(pane) };
        }
    });
    app::relayout(hwnd);
}

// ---- 描く ----

/// 空の区画の案内
const EMPTY_PANE: &str = "パネルのタブや、本体で分離した窓のタイトルバーをここへドラッグ\n\
分離は、パネルの右クリック →「ウィンドウ配置」→「ウィンドウを分離」\n\
右クリック →「パネルを追加」でも足せます";

enum Body {
    /// はめ込んだ窓が描く
    Live,
    /// 文字を出す
    Text(String),
}

struct PaneDraw {
    header: Rect,
    body: Rect,
    content: Body,
    maximized: bool,
}

struct TabDraw {
    rect: Rect,
    text_r: i32,
    title: String,
    active: bool,
    live: bool,
}

#[derive(Default)]
struct Picture {
    panes: Vec<PaneDraw>,
    tabs: Vec<TabDraw>,
    /// ボタンと、その区画を広げているか
    buttons: Vec<(ButtonBox, bool)>,
    /// マウスを載せた（動かしている）区切り
    hot: Option<Rect>,
    /// 下端の帯の高さと文
    banner: Option<(i32, String)>,
}

fn picture(app: &app::App, key: isize) -> Picture {
    let Some(f) = app.frame(key) else { return Picture::default() };
    let full = app.fullscreen.as_ref().map(|s| s.panel);
    let live = |k: &str| {
        app.embedded
            .values()
            .any(|e| e.key == k && e.frame == key && Some(e.hwnd) != full && unsafe { IsWindowVisible(h(e.hwnd)).as_bool() })
    };
    let label_of = |k: &str| {
        f.tabs.iter().find(|t| t.key == k).map(|t| t.label.clone()).unwrap_or_else(|| crate::host::label(k, None))
    };
    let mut panes = Vec::new();
    for pb in f.layout.panes.iter().filter(|p| p.visible) {
        let Some(pane) = f.root.pane(pb.id) else { continue };
        let content = match pane.active_title() {
            None => Body::Text(EMPTY_PANE.into()),
            Some(t) if live(t) => Body::Live,
            Some(t) if app.embedded_by_key(t).is_some_and(|e| Some(e.hwnd) == full) => {
                Body::Text(format!("{}\n全画面に出しています。Esc か再生の停止で戻ります", label_of(t)))
            }
            Some(t) if app.embedded_by_key(t).is_some() => {
                Body::Text(format!("{}\n非表示です。本体の「表示」メニューで出すと、ここに入ります", label_of(t)))
            }
            Some(t) => Body::Text(format!("{}\n本体で「ウィンドウを分離」すると、ここに入ります", label_of(t))),
        };
        panes.push(PaneDraw { header: pb.header, body: pb.body, content, maximized: f.maximized == Some(pb.id) });
    }
    let tabs = f
        .tabs
        .iter()
        .map(|t| {
            let active = f.root.pane(t.pane).is_some_and(|p| p.active == t.index);
            let live = live(&t.key) || app.embedded_by_key(&t.key).is_some();
            TabDraw { rect: t.rect, text_r: t.text_r, title: t.label.clone(), active, live }
        })
        .collect();
    let buttons = f.buttons.iter().map(|b| (b.clone(), f.maximized == Some(b.pane))).collect();
    let hot_id = match &app.mouse {
        Mouse::Splitter { frame, id, .. } if *frame == key => Some(*id),
        _ => app.hover_splitter.filter(|(fr, _)| *fr == key).map(|(_, id)| id),
    };
    let hot = hot_id.and_then(|id| f.layout.splitters.iter().find(|s| s.id == id)).map(|s| s.rect);
    let banner = if f.banner > 0 { app.save_error_text().map(|t| (f.banner, t)) } else { None };
    Picture { panes, tabs, buttons, hot, banner }
}

fn paint(hwnd: HWND) {
    let key = raw(hwnd);
    let m = metrics(hwnd);
    let theme = colors::theme();
    let client = client_rect(hwnd);
    let pic = with_app(|app| picture(app, key)).unwrap_or_default();

    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        let (w, hgt) = (client.w().max(1), client.h().max(1));
        let mem = CreateCompatibleDC(Some(dc));
        let bmp = CreateCompatibleBitmap(dc, w, hgt);
        let old_bmp = SelectObject(mem, bmp.into());
        let old_font = SelectObject(mem, font(m.dpi, false).into());
        SetBkMode(mem, TRANSPARENT);

        fill(mem, client, theme.gap);
        if let Some(r) = pic.hot {
            fill(mem, r, theme.gap_hover);
        }
        for p in &pic.panes {
            fill(mem, p.header, theme.header);
            if let Body::Text(t) = &p.content {
                fill(mem, p.body, theme.body);
                let pad = m.body_pad;
                let mut r = RECT { left: p.body.l + pad, top: p.body.t + pad, right: p.body.r - pad, bottom: p.body.b - pad };
                SetTextColor(mem, COLORREF(theme.text_back));
                let mut text = wide(t);
                // 縦の中央に寄せる（DT_VCENTER は 1 行のときしか効かない）
                let mut calc = r;
                DrawTextW(mem, &mut text, &mut calc, DT_CENTER | DT_WORDBREAK | DT_CALCRECT | DT_NOPREFIX);
                let th = calc.bottom - calc.top;
                r.top += ((r.bottom - r.top) - th).max(0) / 2;
                DrawTextW(mem, &mut text, &mut r, DT_CENTER | DT_WORDBREAK | DT_NOPREFIX);
            }
            if p.maximized {
                // 最大化中の印: 見出しの下に細い線
                fill(mem, Rect::new(p.header.l, p.header.b - m.line, p.header.r, p.header.b), theme.accent);
            }
        }
        for t in &pic.tabs {
            if t.active {
                fill(mem, t.rect, theme.tab_active);
                fill(mem, Rect::new(t.rect.l, t.rect.t, t.rect.r, t.rect.t + m.accent_line), theme.accent);
            }
            // 窓の無いタブは、色に加えて斜体で区別する
            let color = if !t.live {
                theme.text_gone
            } else if t.active {
                theme.text
            } else {
                theme.text_back
            };
            SetTextColor(mem, COLORREF(color));
            SelectObject(mem, font(m.dpi, !t.live).into());
            let mut r = RECT { left: t.rect.l + m.tab_pad, top: t.rect.t, right: t.text_r, bottom: t.rect.b };
            if r.right > r.left {
                let mut text = wide(&t.title);
                DrawTextW(mem, &mut text, &mut r, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
            }
        }
        SelectObject(mem, font(m.dpi, false).into());
        for (b, maximized) in &pic.buttons {
            glyph(mem, b, *maximized, &m, &theme);
        }
        if let Some((height, text)) = &pic.banner {
            let band = Rect::new(client.l, client.b - height, client.r, client.b);
            fill(mem, band, theme.banner);
            SetTextColor(mem, COLORREF(theme.banner_text));
            let mut r = RECT { left: band.l + m.body_pad, top: band.t, right: band.r - m.body_pad, bottom: band.b };
            let mut text = wide(text);
            DrawTextW(mem, &mut text, &mut r, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
        }

        let _ = BitBlt(dc, 0, 0, w, hgt, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old_font);
        SelectObject(mem, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        let _ = EndPaint(hwnd, &ps);
    }
}

/// 見出しのボタンの印
fn glyph(dc: HDC, b: &ButtonBox, maximized: bool, m: &Metrics, theme: &colors::Theme) {
    let (cx, cy) = b.rect.center();
    let half = m.icon / 2;
    let icon = Rect::new(cx - half, cy - half, cx + half, cy + half);
    match &b.kind {
        ButtonKind::Menu => {
            for dy in [-half + m.line, 0, half - m.line] {
                fill(dc, Rect::new(icon.l, cy + dy, icon.r, cy + dy + m.line), theme.text);
            }
        }
        ButtonKind::TabList => unsafe {
            let brush = CreateSolidBrush(COLORREF(theme.text));
            let old_brush = SelectObject(dc, brush.into());
            let old_pen = SelectObject(dc, GetStockObject(NULL_PEN));
            let q = half / 2;
            let points = [POINT { x: icon.l, y: cy - q }, POINT { x: icon.r + 1, y: cy - q }, POINT { x: cx, y: cy + q + 1 }];
            let _ = Polygon(dc, &points);
            SelectObject(dc, old_pen);
            SelectObject(dc, old_brush);
            let _ = DeleteObject(brush.into());
        },
        ButtonKind::Maximize => {
            if maximized {
                // 広げている間は、地を強調の色にして、重ねた 2 つの四角にする
                fill(dc, b.rect.inflate(-m.accent_line), theme.accent);
                let d = m.icon / 4;
                outline(dc, Rect::new(icon.l + d, icon.t, icon.r, icon.b - d), m.line, theme.text);
                let front = Rect::new(icon.l, icon.t + d, icon.r - d, icon.b);
                fill(dc, front, theme.accent);
                outline(dc, front, m.line, theme.text);
            } else {
                outline(dc, icon, m.line, theme.text);
                fill(dc, Rect::new(icon.l, icon.t, icon.r, icon.t + m.line * 2), theme.text);
            }
        }
        ButtonKind::Close(_) => unsafe {
            let pen = CreatePen(PS_SOLID, m.line, COLORREF(theme.text));
            let old = SelectObject(dc, pen.into());
            let r = icon.inflate(-m.line);
            let _ = MoveToEx(dc, r.l, r.t, None);
            let _ = LineTo(dc, r.r + 1, r.b + 1);
            let _ = MoveToEx(dc, r.r, r.t, None);
            let _ = LineTo(dc, r.l - 1, r.b + 1);
            SelectObject(dc, old);
            let _ = DeleteObject(pen.into());
        },
    }
}

fn outline(dc: HDC, r: Rect, t: i32, color: u32) {
    fill(dc, Rect::new(r.l, r.t, r.r, r.t + t), color);
    fill(dc, Rect::new(r.l, r.b - t, r.r, r.b), color);
    fill(dc, Rect::new(r.l, r.t, r.l + t, r.b), color);
    fill(dc, Rect::new(r.r - t, r.t, r.r, r.b), color);
}

fn fill(dc: HDC, r: Rect, color: u32) {
    if r.is_empty() {
        return;
    }
    unsafe {
        let brush = CreateSolidBrush(COLORREF(color));
        let rc = RECT { left: r.l, top: r.t, right: r.r, bottom: r.b };
        FillRect(dc, &rc, brush);
        let _ = DeleteObject(brush.into());
    }
}
