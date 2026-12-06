//! プレビュー再生の間だけの全画面（v0.6.0。仕様 `AI/specifications/20261206_SplitLayout_H_v060_play_fullscreen_spec.md`）
//!
//! 印を付けた区画（`model::Pane::play_fullscreen`）の前のタブの窓を、再生の間だけ、その区画の枠があるモニター全体を覆う
//! 枠なしの窓（所有者はメイン窓）へ移し、戻す条件が来たら元の枠の子に戻す。
//! 窓は本体が前面の間だけ最前面にする（タスクバーより前に出すため）。別のアプリへ移ったら最前面を外して後ろへ下げる。
//!
//! 全画面の窓は一時のもの。`App::frames` に入れないので、保存・「直前の配置」・ドラッグの落とし先の対象の外。
//! 移している間も、窓は `App::embedded` に元の枠のまま残る（並べ直しと自己点検は `panel` で除く）。

use std::time::Instant;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetStockObject, BLACK_BRUSH, HBRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, IsWindowEnabled, ReleaseCapture, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::{self, with_app};
use crate::frame;
use crate::host::{self, h, raw};

const CLASS_NAME: PCWSTR = w!("SplitLayout_H_Fullscreen");
const TIMER_ESC: usize = 1;
const ESC_POLL_MS: u32 = 30;
const VK_ESC: usize = 0x1B;
/// 別のアプリへ移る切り替えが済んでから、後ろへ下げる
const WM_FS_LOWER: u32 = WM_APP + 1;

/// 全画面に出している窓
#[derive(Clone, Debug)]
pub struct Fullscreen {
    /// 全画面の窓
    pub hwnd: isize,
    /// 移したはめ込みの窓
    pub panel: isize,
    /// 戻す先の枠
    pub frame: isize,
    /// タブの鍵
    pub key: String,
    /// モニターの矩形（画面座標）
    pub monitor: RECT,
}

/// 今、全画面に出しているはめ込みの窓
pub fn panel() -> Option<isize> {
    with_app(|a| a.fullscreen.as_ref().map(|f| f.panel)).flatten()
}

/// 窓（印の区画の枠）があるモニターの全体
#[cfg(not(test))]
fn monitor_rect(window: HWND) -> Option<RECT> {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    unsafe {
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
        GetMonitorInfoW(monitor, &mut info).as_bool().then_some(info.rcMonitor)
    }
}

/// テストは画面の外の矩形を使う（操作中の画面を覆わない）
#[cfg(test)]
pub const TEST_MONITOR: RECT = RECT { left: -30000, top: -30000, right: -30000 + 1920, bottom: -30000 + 1080 };

#[cfg(test)]
thread_local! {
    /// モニターを聞いた窓
    pub static TEST_MONITOR_OF: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
    /// 前面の窓を本体のものとみなすか
    pub static TEST_OURS: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

#[cfg(test)]
fn monitor_rect(window: HWND) -> Option<RECT> {
    TEST_MONITOR_OF.with(|c| c.set(raw(window)));
    Some(TEST_MONITOR)
}

/// 本体の編集状態が変わった（主の枠へ投げたメッセージで、UI スレッドから）
pub fn edit_state_changed() {
    if !crate::EDIT_HANDLE.is_ready() {
        return;
    }
    match crate::EDIT_HANDLE.get_edit_state() {
        Ok(state) => on_state(state),
        Err(e) => tracing::warn!("編集状態を読めなかった: {e}"),
    }
}

/// 全画面に出すのは再生だけ。出力と編集では戻す
pub fn on_state(state: aviutl2::generic::EditState) {
    use aviutl2::generic::EditState;
    let playing = state == EditState::Preview;
    let was = with_app(|a| std::mem::replace(&mut a.playing, playing)).unwrap_or(playing);
    match state {
        // 始まりだけで入る（Esc で戻した後は、次の再生まで入らない）
        EditState::Preview if !was => enter(),
        EditState::Preview => {}
        EditState::Edit => {
            leave("停止");
        }
        EditState::Save => {
            leave("出力の開始");
        }
    }
}

fn size_of(hwnd: HWND) -> (i32, i32) {
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut r);
    }
    (r.right - r.left, r.bottom - r.top)
}

fn log_line(what: &str, fs: &Fullscreen, reason: &str, started: Instant) {
    let name = host::label(&fs.key, Some(fs.panel));
    let (mw, mh) = (fs.monitor.right - fs.monitor.left, fs.monitor.bottom - fs.monitor.top);
    let panel = h(fs.panel);
    let (pw, ph) = if unsafe { IsWindow(Some(panel)).as_bool() } { size_of(panel) } else { (0, 0) };
    tracing::info!(
        "{what}: タブ「{name}」、モニター {mw}x{mh}、はめ込んだ窓 {pw}x{ph}、理由: {reason}、{:.1} ms",
        started.elapsed().as_secs_f64() * 1000.0
    );
}

/// 印を付けた区画の前のタブを全画面に出す。対象が無ければ何もしない
fn enter() {
    let started = Instant::now();
    let target = with_app(|app| {
        if app.suspended || app.fullscreen.is_some() {
            return None;
        }
        let (frame, key) = app.frames.iter().find_map(|f| {
            let pane = f.root.panes().into_iter().find(|p| p.play_fullscreen)?;
            Some((f.hwnd, pane.active_title()?.to_string()))
        })?;
        let panel = app.embedded_by_key(&key).filter(|e| e.frame == frame)?.hwnd;
        Some((app.main_window, frame, key, panel))
    })
    .flatten();
    let Some((main, frame_hwnd, key, panel)) = target else { return };
    let usable = unsafe { IsWindow(Some(h(panel))).as_bool() && IsWindowVisible(h(frame_hwnd)).as_bool() };
    if !usable || host::host_hidden(h(panel)) {
        return;
    }
    let Some(monitor) = monitor_rect(h(frame_hwnd)) else {
        tracing::warn!("モニターの大きさが読めないので、全画面にしない");
        return;
    };
    // 押している途中のマウスの操作は取り消してから移す
    frame::cancel_mouse();
    unsafe {
        let _ = ReleaseCapture();
    }
    // 先に焦点をはめ込んだパネルへ置く（停止の空白キーが届くように）
    host::activate_panel(h(panel));
    let Some(win) = create_window(h(main), monitor) else {
        tracing::warn!("全画面の窓を作れなかった");
        return;
    };
    let fs = Fullscreen { hwnd: raw(win), panel, frame: frame_hwnd, key, monitor };
    // 移す前に覚える（移す間の並べ直しと自己点検が、この窓を除けるように）
    with_app(|a| a.fullscreen = Some(fs.clone()));
    let (w, h_) = (monitor.right - monitor.left, monitor.bottom - monitor.top);
    if !host::reparent(h(panel), win) {
        with_app(|a| a.fullscreen = None);
        unsafe {
            let _ = DestroyWindow(win);
        }
        tracing::warn!("全画面の窓へ移せなかった");
        app::relayout(h(frame_hwnd));
        return;
    }
    host::fill(h(panel), RECT { left: 0, top: 0, right: w, bottom: h_ });
    host::set_shown(h(panel), true);
    unsafe {
        // 本体より前に出す。最前面にするのは本体が前面のときだけ
        let order = if ours_foreground() { HWND_TOPMOST } else { HWND_TOP };
        let _ = SetWindowPos(win, Some(order), monitor.left, monitor.top, w, h_, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        SetTimer(Some(win), TIMER_ESC, ESC_POLL_MS, None);
    }
    focus_panel(h(panel));
    app::relayout(h(frame_hwnd));
    log_line("全画面にした", &fs, "再生の開始", started);
}

/// 親を付け替えると焦点が外れることがあるので、置き直す
fn focus_panel(panel: HWND) {
    host::activate_panel(panel);
    unsafe {
        let focus = GetFocus();
        if focus != panel && !IsChild(panel, focus).as_bool() {
            let _ = SetFocus(Some(panel));
        }
    }
}

/// 全画面を終えて、窓を元の枠へ戻す。全画面でなければ何もしないで偽。**状態を借りている間に呼ばない**
pub fn leave(reason: &str) -> bool {
    leave_with(reason, true)
}

/// `destroy` が偽なら、全画面の窓は壊されている最中なので壊さない
fn leave_with(reason: &str, destroy: bool) -> bool {
    let started = Instant::now();
    let Some(fs) = with_app(|a| a.fullscreen.take()).flatten() else { return false };
    let (win, panel, back) = (h(fs.hwnd), h(fs.panel), h(fs.frame));
    let alive = unsafe { IsWindow(Some(panel)).as_bool() && IsChild(win, panel).as_bool() };
    if alive {
        // 戻す先が無ければ、枠の子にできないので本体の分離の窓に戻す（全画面の窓と一緒に壊さない）
        let ok = unsafe { IsWindow(Some(back)).as_bool() } && host::reparent(panel, back);
        host::forget_target(fs.panel);
        if !ok {
            if let Some(e) = with_app(|a| a.embedded.remove(&fs.panel)).flatten() {
                host::release(&e, None, false);
            }
        }
    }
    unsafe {
        if IsWindow(Some(win)).as_bool() {
            let _ = KillTimer(Some(win), TIMER_ESC);
            if destroy {
                let _ = DestroyWindow(win);
            }
        }
        if IsWindow(Some(back)).as_bool() {
            app::relayout(back);
            // 本体がモーダルの窓を出している間は、焦点をその窓に残す
            if alive && IsWindowVisible(panel).as_bool() && !modal() {
                focus_panel(panel);
            }
        }
    }
    log_line("全画面から戻した", &fs, reason, started);
    true
}

/// はめ込んだ窓に Esc が届いた。窓の手続きの中で親を付け替えないよう、主の枠へ投げてから戻す
pub fn post_escape(panel: isize) {
    let win = app::try_app(|a| a.fullscreen.as_ref().filter(|f| f.panel == panel).map(|f| f.hwnd)).flatten();
    if let Some(w) = win {
        crate::post_to_main_frame(app::WM_APP_FS_ESC, w as usize);
    }
}

/// 投げた Esc を受ける。その間に別の全画面になっていたら何もしない
pub fn escape_posted(win: isize) {
    leave_window(win, "Esc");
}

/// 全画面の窓が `win` のままなら戻す
fn leave_window(win: isize, reason: &str) {
    if with_app(|a| a.fullscreen.as_ref().is_some_and(|f| f.hwnd == win)).unwrap_or(false) {
        leave(reason);
    }
}

/// 本体のメイン窓が止められている（モーダルの窓が出ている）
fn modal() -> bool {
    let main = with_app(|a| a.main_window).unwrap_or(0);
    main != 0 && unsafe { IsWindow(Some(h(main))).as_bool() && !IsWindowEnabled(h(main)).as_bool() }
}

#[cfg(test)]
fn ours_foreground() -> bool {
    TEST_OURS.with(|c| c.get())
}

/// 前面の窓が本体のプロセスのものか
#[cfg(not(test))]
fn ours_foreground() -> bool {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid));
        pid == windows::Win32::System::Threading::GetCurrentProcessId()
    }
}

fn set_order(win: HWND, after: HWND) {
    unsafe {
        let _ = SetWindowPos(win, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
}

/// 別のアプリへ移った: 最前面を外し、前面になった窓のすぐ後ろへ下げる
fn lower(win: HWND) {
    if ours_foreground() {
        set_order(win, HWND_TOPMOST);
        return;
    }
    set_order(win, HWND_NOTOPMOST);
    // テストは操作中の画面の窓を基準にしない
    if cfg!(test) {
        return;
    }
    unsafe {
        let front = GetForegroundWindow();
        if !front.0.is_null() && front != win && GetWindowLongPtrW(front, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 == 0 {
            set_order(win, front);
        }
    }
}

/// 点（画面座標）が全画面の窓の上か
pub fn covers(app: &app::App, pt: POINT) -> bool {
    app.fullscreen
        .as_ref()
        .is_some_and(|f| pt.x >= f.monitor.left && pt.x < f.monitor.right && pt.y >= f.monitor.top && pt.y < f.monitor.bottom)
}

fn create_window(owner: HWND, r: RECT) -> Option<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).ok()?,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CLASS_NAME,
            w!("分割レイアウト（全画面）"),
            WS_POPUP | WS_CLIPCHILDREN,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            Some(owner),
            None,
            Some(instance.into()),
            None,
        )
        .ok()
    }
}

pub fn unregister_class() {
    unsafe {
        if let Ok(instance) = GetModuleHandleW(None) {
            let _ = UnregisterClassW(CLASS_NAME, Some(instance.into()));
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    crate::guard::run("fullscreen_proc", || window_proc_inner(hwnd, msg, wp, lp)).unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp))
}

unsafe fn window_proc_inner(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        // 本体がモーダルの窓を出したら、覆いを外して見えるようにする。
        // 焦点が中の窓の子（別のスレッドの窓のこともある）にあると Esc が `panel_proc` に来ないので、キーの状態も見る
        WM_TIMER if wp.0 == TIMER_ESC => {
            if modal() {
                leave("モーダル");
            } else if frame::esc_down() && ours_foreground() {
                escape_posted(raw(hwnd));
            }
            LRESULT(0)
        }
        WM_ACTIVATEAPP => {
            if wp.0 == 0 {
                set_order(hwnd, HWND_NOTOPMOST);
                let _ = PostMessageW(Some(hwnd), WM_FS_LOWER, WPARAM(0), LPARAM(0));
            } else {
                set_order(hwnd, HWND_TOPMOST);
            }
            LRESULT(0)
        }
        WM_FS_LOWER => {
            lower(hwnd);
            LRESULT(0)
        }
        WM_KEYDOWN if wp.0 == VK_ESC => {
            crate::post_to_main_frame(app::WM_APP_FS_ESC, raw(hwnd) as usize);
            LRESULT(0)
        }
        // Alt+F4 など。動きは Esc と同じで、ログの理由だけを分ける
        WM_CLOSE => {
            leave_window(raw(hwnd), "全画面の窓を閉じる操作");
            LRESULT(0)
        }
        // 所有者ごと壊されるときも、中の窓を先に逃がす（子はこの後に壊される）
        WM_DESTROY => {
            if with_app(|a| a.fullscreen.as_ref().is_some_and(|f| f.hwnd == raw(hwnd))).unwrap_or(false) {
                leave_with("全画面の窓が壊された", false);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
