//! 窓の結合テスト（cargo test。本体なしで、本体の偽物の窓に対して動かす）
//!
//! 本体と同じクラス名 `aviutl2Manager` のメイン窓と、分離したパネルの窓（所有者がメイン窓の最上位の窓）を作り、
//! プラグインの登録と同じ手順で枠を組み立てる。そこへ実際の窓のメッセージ（クリック・ドラッグ・本体の移動や表示の切り替え・
//! 閉じる）を流し、画面の遷移が正しいかを、自己点検（`check::violations`）と場面ごとの期待値で確かめる。
//!
//! 窓は画面の外（-20000）に作り、前面に出さない。テストの間も、操作中の画面には何も出ない。
//! 窓はスレッドに属するので、場面は 1 つのテストの中で順に回す（`win_harness_all`）。

use std::cell::Cell;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, IsWindowEnabled, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::{self, with_app, App, Frame, Mouse, PaneOp, MAIN_FRAME};
use crate::check;
use crate::drag;
use crate::fullscreen;
use crate::frame::{self, ButtonKind, FrameKind};
use crate::help;
use crate::host::{self, h, raw};
use crate::menu;
use crate::model::{self, Dock, Node, Rect, Target};
use crate::store::{self, Store};
use crate::tooltip;
use aviutl2::generic::EditState;

const ORIGIN: i32 = -20000;

thread_local! {
    /// 偽物のメイン窓が WM_CLOSE で閉じるか（偽なら閉じるのを取り消した扱い）
    static CLOSE_DESTROYS: Cell<bool> = const { Cell::new(false) };
    /// 窓ごとの、位置か大きさが変わった回数（本体のパネルはそのたびに描き直すので、少ないほどよい）
    static MOVED: std::cell::RefCell<std::collections::HashMap<isize, u32>> = std::cell::RefCell::new(Default::default());
}

fn moved(hwnd: HWND) -> u32 {
    MOVED.with(|m| m.borrow().get(&raw(hwnd)).copied().unwrap_or(0))
}

unsafe extern "system" fn fake_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_CLOSE && !CLOSE_DESTROYS.with(|c| c.get()) {
        return LRESULT(0);
    }
    if msg == WM_WINDOWPOSCHANGED {
        let pos = &*(lp.0 as *const WINDOWPOS);
        if !pos.flags.contains(SWP_NOMOVE) || !pos.flags.contains(SWP_NOSIZE) {
            MOVED.with(|m| *m.borrow_mut().entry(raw(hwnd)).or_insert(0) += 1);
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn test_dir() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("split_layout_h_harness_{}", std::process::id()))
}

fn store_file() -> std::path::PathBuf {
    test_dir().join("layouts.json")
}

fn register_fake_class() {
    unsafe {
        let instance = GetModuleHandleW(None).unwrap();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(fake_proc),
            hInstance: instance.into(),
            lpszClassName: w!("aviutl2Manager"),
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }
}

fn pump() {
    unsafe {
        let mut msg = MSG::default();
        for _ in 0..100 {
            let mut any = false;
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                any = true;
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if !any {
                break;
            }
        }
    }
}

fn pump_for(ms: u64) {
    let until = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < until {
        pump();
        std::thread::sleep(Duration::from_millis(10));
    }
    pump();
}

fn lp(x: i32, y: i32) -> LPARAM {
    LPARAM((((y as i16 as u16 as u32) << 16) | (x as i16 as u16 as u32)) as isize)
}

fn send(hwnd: HWND, msg: u32, wp: usize, l: LPARAM) {
    unsafe {
        SendMessageW(hwnd, msg, Some(WPARAM(wp)), Some(l));
    }
}

fn assert_ok(ctx: &str) {
    pump();
    let v = check::violations();
    assert!(v.is_empty(), "{ctx}: 自己点検で崩れ {v:#?}");
}

struct Harness {
    main: HWND,
    frame: HWND,
    panels: Vec<(String, HWND)>,
}

impl Harness {
    /// 偽物の本体を組み立てる。`root` は主の枠の配置、`panels` は分離したパネル（題, プラグインの窓か）
    fn new(root: Node, store: Option<Store>, panels: &[(&str, bool)]) -> Harness {
        register_fake_class();
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let main = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("aviutl2Manager"),
                w!("偽物の本体"),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                ORIGIN,
                ORIGIN,
                1600,
                900,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .unwrap();
            let _ = ShowWindow(main, SW_SHOWNA);
            // 枠（本体の register_window_client と同じく、WS_CHILD を付けてメイン窓の子にする）
            let frame = frame::create_main("分割レイアウト").unwrap();
            MAIN_FRAME.store(raw(frame), Ordering::Release);
            let st = GetWindowLongPtrW(frame, GWL_STYLE);
            SetWindowLongPtrW(frame, GWL_STYLE, (st & !(WS_POPUP.0 as isize)) | WS_CHILD.0 as isize);
            let _ = SetParent(frame, Some(main));
            let mut store = store.unwrap_or_default();
            store.current.main = root.clone();
            let frames = vec![Frame::new(raw(frame), FrameKind::Main, root)];
            app::install(App::new(raw(main), store, true, store_file(), frames));
            assert!(host::hook_main(main));
            host::install_win_event();
            let _ = SetWindowPos(frame, None, 0, 0, 1580, 860, SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW);
            let mut hz = Harness { main, frame, panels: Vec::new() };
            for (i, (t, plugin)) in panels.iter().enumerate() {
                hz.add_panel(t, *plugin, i as i32);
            }
            pump();
            hz
        }
    }

    fn add_panel(&mut self, title: &str, plugin: bool, i: i32) -> HWND {
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let t = wide(title);
            let p = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("aviutl2Manager"),
                PCWSTR(t.as_ptr()),
                WS_OVERLAPPEDWINDOW,
                ORIGIN + 100 + i * 30,
                ORIGIN + 100 + i * 20,
                400 + i,
                300 + i,
                Some(self.main),
                None,
                Some(instance.into()),
                None,
            )
            .unwrap();
            if plugin {
                let _ = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    w!("プラグインの中身"),
                    WS_CHILD | WS_VISIBLE,
                    0,
                    0,
                    100,
                    100,
                    Some(p),
                    None,
                    Some(instance.into()),
                    None,
                );
            }
            let _ = ShowWindow(p, SW_SHOWNA);
            self.panels.push((title.to_string(), p));
            p
        }
    }

    /// プラグインの窓（中の窓の題を `inner` にする。手掛かりは「Static|<inner>」）
    fn add_plugin(&mut self, title: &str, inner: &str, i: i32) -> HWND {
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let t = wide(title);
            let p = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("aviutl2Manager"),
                PCWSTR(t.as_ptr()),
                WS_OVERLAPPEDWINDOW,
                ORIGIN + 100 + i * 30,
                ORIGIN + 100 + i * 20,
                400 + i,
                300 + i,
                Some(self.main),
                None,
                Some(instance.into()),
                None,
            )
            .unwrap();
            let inner = wide(inner);
            let _ = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR(inner.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                0,
                0,
                100,
                100,
                Some(p),
                None,
                Some(instance.into()),
                None,
            );
            let _ = ShowWindow(p, SW_SHOWNA);
            self.panels.push((title.to_string(), p));
            p
        }
    }

    fn panel(&self, title: &str) -> HWND {
        self.panels.iter().find(|p| p.0 == title).map(|p| p.1).unwrap_or_else(|| panic!("パネル {title} が無い"))
    }

    fn tab_rect(&self, key: &str) -> Rect {
        with_app(|a| a.frames.iter().flat_map(|f| f.tabs.iter()).find(|t| t.key == key).map(|t| t.rect))
            .flatten()
            .unwrap_or_else(|| panic!("タブ {key} が無い"))
    }

    fn pane_body(&self, key: &str) -> Rect {
        with_app(|a| {
            let f = a.frame(raw(self.frame))?;
            let id = f.root.pane_of(key)?;
            f.layout.pane_box(id).map(|p| p.body)
        })
        .flatten()
        .unwrap_or_else(|| panic!("区画 {key} が無い"))
    }

    fn root(&self) -> Node {
        with_app(|a| a.frame(raw(self.frame)).map(|f| f.root.clone())).flatten().unwrap()
    }

    fn is_embedded(&self, hwnd: HWND) -> bool {
        with_app(|a| a.embedded.contains_key(&raw(hwnd))).unwrap_or(false)
    }

    fn active_of(&self, key: &str) -> Option<String> {
        let root = self.root();
        let id = root.pane_of(key)?;
        root.pane(id)?.active_title().map(|s| s.to_string())
    }

    /// 枠のクライアント座標でドラッグする（押す → 動かす → 離す）
    fn drag(&self, from: (i32, i32), to: (i32, i32)) {
        let f = self.frame;
        send(f, WM_LBUTTONDOWN, 1, lp(from.0, from.1));
        for k in 1..=6 {
            let x = from.0 + (to.0 - from.0) * k / 6;
            let y = from.1 + (to.1 - from.1) * k / 6;
            send(f, WM_MOUSEMOVE, 1, lp(x, y));
        }
        send(f, WM_LBUTTONUP, 0, lp(to.0, to.1));
        pump();
    }

    fn click(&self, at: (i32, i32)) {
        send(self.frame, WM_LBUTTONDOWN, 1, lp(at.0, at.1));
        send(self.frame, WM_LBUTTONUP, 0, lp(at.0, at.1));
        pump();
    }

    /// 区画の中央のガイド（dock）の中心（枠のクライアント座標）
    fn guide(&self, key: &str, dock: Dock) -> (i32, i32) {
        let m = frame::metrics(self.frame);
        let (_, r) = model::pane_guides(self.pane_body(key), m.guide).into_iter().find(|g| g.0 == dock).unwrap();
        r.center()
    }

    /// 窓の位置（枠のクライアント座標）
    fn rect_in_frame(&self, hwnd: HWND) -> (i32, i32, i32, i32) {
        unsafe {
            let mut r = RECT::default();
            let _ = GetWindowRect(hwnd, &mut r);
            let mut tl = POINT { x: r.left, y: r.top };
            let _ = ScreenToClient(self.frame, &mut tl);
            (tl.x, tl.y, r.right - r.left, r.bottom - r.top)
        }
    }

    fn visible(&self, hwnd: HWND) -> bool {
        unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_VISIBLE.0 != 0 }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        unsafe {
            app::release_all(false);
            let floats: Vec<isize> = with_app(|a| a.frames.iter().filter(|f| f.kind == FrameKind::Float).map(|f| f.hwnd).collect()).unwrap_or_default();
            host::uninstall(Some(self.main));
            drag::destroy_overlay();
            help::destroy();
            tooltip::destroy_all();
            for f in floats {
                let _ = DestroyWindow(h(f));
            }
            let _ = DestroyWindow(self.frame);
            for (_, p) in &self.panels {
                if IsWindow(Some(*p)).as_bool() {
                    let _ = DestroyWindow(*p);
                }
            }
            CLOSE_DESTROYS.with(|c| c.set(true));
            let _ = DestroyWindow(self.main);
            CLOSE_DESTROYS.with(|c| c.set(false));
            let _ = app::take();
            MAIN_FRAME.store(0, Ordering::Release);
            pump();
        }
    }
}

/// [A | B,C] / [D,E]（上の左右と下）。F はどこにも無い
fn base_layout() -> Node {
    let mut n = Node::default();
    n.insert(Target::Root, "A", Dock::Center);
    let a = n.pane_of("A").unwrap();
    n.insert(Target::Pane(a), "B", Dock::Right);
    let b = n.pane_of("B").unwrap();
    n.insert(Target::Pane(b), "C", Dock::Center);
    n.set_active(b, 0);
    n.insert(Target::Root, "D", Dock::Bottom);
    let d = n.pane_of("D").unwrap();
    n.insert(Target::Pane(d), "E", Dock::Center);
    n.set_active(d, 0);
    n
}

const BASE: [(&str, bool); 6] = [("A", false), ("B", false), ("C", true), ("D", false), ("E", true), ("F", false)];

fn s_embed_and_tabs() {
    let hz = Harness::new(base_layout(), None, &BASE);
    for t in ["A", "B", "C", "D", "E"] {
        assert!(hz.is_embedded(hz.panel(t)), "{t} がはめ込まれていない");
    }
    assert!(!hz.is_embedded(hz.panel("F")), "配置に無い F がはめ込まれた");
    assert!(unsafe { GetParent(hz.panel("F")) }.is_err() || unsafe { GetParent(hz.panel("F")) }.unwrap() != hz.frame);
    assert!(hz.visible(hz.panel("B")) && !hz.visible(hz.panel("C")), "前のタブ B と裏のタブ C");
    assert_eq!(hz.rect_in_frame(hz.panel("A")), {
        let b = hz.pane_body("A");
        (b.l, b.t, b.w(), b.h())
    });
    assert_ok("はめ込んだ直後");

    // タブのクリックで切り替わり、焦点が移る。関係の無い区画の窓（A・D・E）は動かさない
    // 裏に回る B も動かさない（隠すだけ。動かすと本体のパネルは描き直す）
    let before: Vec<u32> = ["A", "B", "D", "E"].iter().map(|t| moved(hz.panel(t))).collect();
    let c = hz.tab_rect("C").center();
    hz.click(c);
    let after: Vec<u32> = ["A", "B", "D", "E"].iter().map(|t| moved(hz.panel(t))).collect();
    assert_eq!(before, after, "タブの切り替えで、関係の無い窓か裏に回る窓が動いた");
    assert_eq!(hz.active_of("C").as_deref(), Some("C"));
    assert!(hz.visible(hz.panel("C")) && !hz.visible(hz.panel("B")));
    assert_eq!(unsafe { GetFocus() }, hz.panel("C"), "焦点が C に移っていない");
    assert_ok("タブのクリック");

    // 見出しの中で並べ替える（B を C の右へ）
    let b = hz.tab_rect("B").center();
    let c = hz.tab_rect("C");
    hz.drag(b, (c.r - 2, c.center().1));
    let root = hz.root();
    let pane = root.pane(root.pane_of("B").unwrap()).unwrap();
    assert_eq!(pane.tabs, vec!["C", "B"], "並べ替え");
    assert_ok("並べ替え");
}

fn s_drag_dock_and_out() {
    let hz = Harness::new(base_layout(), None, &BASE);
    // D を A の右のガイドへ: A の区画が左右に分かれる
    let d = hz.tab_rect("D").center();
    hz.drag(d, hz.guide("A", Dock::Right));
    let root = hz.root();
    assert_ne!(root.pane_of("D"), root.pane_of("E"), "D が E の区画から出ていない");
    assert_ne!(root.pane_of("D"), root.pane_of("A"));
    assert!(hz.pane_body("D").l > hz.pane_body("A").l, "D が A の右に無い");
    assert_ok("区画の右へ落とす");

    // E を枠の外で離す: 本体の分離の窓に戻る
    let e = hz.tab_rect("E").center();
    hz.drag(e, (-3000, -3000));
    let p = hz.panel("E");
    assert!(!hz.is_embedded(p), "E が外れていない");
    assert!(!hz.root().contains("E"));
    unsafe {
        assert!(GetParent(p).is_err() || GetParent(p).unwrap().0.is_null() || GetParent(p).unwrap() == hz.main, "E の親");
        assert_eq!(GetWindow(p, GW_OWNER).ok(), Some(hz.main), "E の所有者がメイン窓に戻っていない");
        let st = GetWindowLongPtrW(p, GWL_STYLE) as u32;
        assert!(st & WS_CHILD.0 == 0 && st & WS_CAPTION.0 == WS_CAPTION.0, "E のスタイルが戻っていない");
        assert!(hz.visible(p) && !host::is_cloaked(p));
    }
    assert_ok("枠の外へ出す");

    // 外した E を、メニューの「パネルを追加」と同じく A の区画のタブに入れる
    let a = hz.root().pane_of("A").unwrap();
    app::add_window(hz.panel("E"), hz.frame, Target::Pane(a), Dock::Center);
    pump();
    assert_eq!(hz.active_of("A").as_deref(), Some("E"));
    assert_ok("パネルを追加");
}

fn s_splitter_and_maximize() {
    let hz = Harness::new(base_layout(), None, &BASE);
    // 上下の区切りを 120px 下げる: 上の区画の高さが増え、A と B の幅は変わらない
    let (sp, a_before, b_before) = with_app(|a| {
        let f = a.frame(raw(hz.frame)).unwrap();
        let sp = *f.layout.splitters.iter().find(|s| s.axis == model::Axis::Vertical).unwrap();
        (sp, f.layout.pane_box(f.root.pane_of("A").unwrap()).unwrap().rect, f.layout.pane_box(f.root.pane_of("B").unwrap()).unwrap().rect)
    })
    .unwrap();
    let (cx, cy) = sp.rect.center();
    let c_moves = moved(hz.panel("C"));
    hz.drag((cx, cy), (cx, cy + 120));
    assert_eq!(moved(hz.panel("C")), c_moves, "裏のタブ C を区切りのドラッグで動かした");
    let a_after = hz.pane_body("A");
    assert!((a_after.h() + 24 - a_before.h() - 120).abs() <= 2, "上の区画が 120px 伸びていない: {a_before:?} → {a_after:?}");
    assert_eq!(hz.pane_body("B").w(), b_before.w(), "B の幅が変わった");
    assert_ok("上下の区切り");

    // 見出しのダブルクリックで A の区画を広げる・戻す
    let ha = hz.tab_rect("A");
    let at = (ha.r + 30, ha.center().1);
    send(hz.frame, WM_LBUTTONDBLCLK, 1, lp(at.0, at.1));
    pump();
    assert!(hz.visible(hz.panel("A")) && !hz.visible(hz.panel("B")) && !hz.visible(hz.panel("D")), "最大化で他が隠れていない");
    assert_ok("最大化");
    send(hz.frame, WM_LBUTTONDBLCLK, 1, lp(at.0, at.1));
    pump();
    assert!(hz.visible(hz.panel("B")) && hz.visible(hz.panel("D")));
    assert_ok("最大化を戻す");
}

fn s_host_actions() {
    let hz = Harness::new(base_layout(), None, &BASE);
    let a = hz.panel("A");
    // 本体が動かした → 区画へ押し返す
    unsafe {
        let _ = SetWindowPos(a, None, 5, 5, 50, 50, SWP_NOZORDER | SWP_NOACTIVATE);
    }
    assert_ok("本体が動かした");
    // 本体が隠した（表示を切った）→ タブは残り、点検の対象外。出したら戻る
    unsafe {
        let _ = ShowWindow(a, SW_HIDE);
    }
    pump();
    assert!(host::host_hidden(a) && hz.root().contains("A"));
    assert_ok("本体が隠した");
    unsafe {
        let _ = ShowWindow(a, SW_SHOWNA);
    }
    assert_ok("本体が出した");
    assert!(hz.visible(a));

    // 裏のタブ C を本体が 1 枚だけ前面に出した → C が前に出る
    assert_eq!(hz.active_of("C").as_deref(), Some("B"));
    unsafe {
        let _ = SetWindowPos(hz.panel("C"), Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
    pump();
    assert_eq!(hz.active_of("C").as_deref(), Some("C"), "1 枚だけ前面に出したのにタブが前に出ない");
    assert_ok("1 枚だけ前面");

    // 裏のタブ B と E を 1 回の操作でまとめて前面に出した → どちらも動かない
    unsafe {
        let _ = SetWindowPos(hz.panel("B"), Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        let _ = SetWindowPos(hz.panel("E"), Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
    pump();
    assert_eq!(hz.active_of("B").as_deref(), Some("C"), "まとめて前面に出したのにタブが動いた");
    assert_eq!(hz.active_of("E").as_deref(), Some("D"));
    assert_ok("まとめて前面");

    // 題が変わる → タブの名前が今の題、鍵はそのまま
    unsafe {
        let _ = SetWindowTextW(hz.panel("D"), w!("D [項目]"));
    }
    pump();
    assert!(hz.root().contains("D"));
    let label = with_app(|x| x.frames[0].tabs.iter().find(|t| t.key == "D").map(|t| t.label.clone())).flatten();
    assert_eq!(label.as_deref(), Some("D [項目]"));
    assert_ok("題が変わる");

    // 本体が窓を壊した（エリアへ戻した）→ タブは灰色で残る。同じ題で出し直すと同じタブに入る
    unsafe {
        let _ = DestroyWindow(a);
    }
    pump();
    assert!(hz.root().contains("A") && with_app(|x| x.embedded_by_key("A").is_none()).unwrap());
    assert_ok("本体が壊した");
    let mut hz = hz;
    hz.panels.retain(|p| p.0 != "A");
    let a2 = hz.add_panel("A", false, 9);
    pump();
    assert!(hz.is_embedded(a2), "出し直した A が入らない");
    assert_ok("出し直した");
}

fn s_close_cancel_and_restart() {
    let hz = Harness::new(base_layout(), None, &BASE);
    // はめ込む前の位置を控える
    let before: Vec<(String, isize, [i32; 4])> = with_app(|a| a.embedded.values().map(|e| (e.key.clone(), e.hwnd, e.top_rect())).collect()).unwrap();
    // 閉じる（偽物の本体は取り消す）: その場で全部が元の最上位の窓に戻り、クロークで隠れている
    send(hz.main, WM_CLOSE, 0, LPARAM(0));
    for (k, p, r) in &before {
        let p = h(*p);
        unsafe {
            assert!(GetWindow(p, GW_OWNER).ok() == Some(hz.main), "{k} の所有者");
            let st = GetWindowLongPtrW(p, GWL_STYLE) as u32;
            assert!(st & WS_CHILD.0 == 0, "{k} が子のまま");
            let mut wr = RECT::default();
            let _ = GetWindowRect(p, &mut wr);
            assert_eq!([wr.left, wr.top, wr.right - wr.left, wr.bottom - wr.top], *r, "{k} の位置が元に戻っていない");
            assert!(host::is_cloaked(p), "{k} が隠れていない（終了時にばらけて見える）");
        }
    }
    // 閉じるのが取り消された → 1 秒後にはめ込み直す（クロークは解ける）
    pump_for(1400);
    for (k, p, _) in &before {
        assert!(hz.is_embedded(h(*p)), "{k} がはめ込み直されていない");
        assert!(!host::is_cloaked(h(*p)), "{k} のクロークが残っている");
    }
    assert_ok("閉じるのを取り消した");

    // 次の起動（題が変わった色設定の窓を、前回の位置で見分ける）
    let store = with_app(|a| {
        a.save();
        a.store.clone()
    })
    .unwrap();
    let rect_a = store.rects.get("A").copied().unwrap();
    drop(hz);
    let mut root = base_layout();
    root.renumber();
    let hz = Harness::new(root, Some(store), &[("B", false), ("C", true), ("D", false), ("E", true)]);
    let mut hz = hz;
    let renamed = hz.add_panel("対象 [項目]", false, 0);
    unsafe {
        let _ = SetWindowPos(renamed, None, rect_a[0], rect_a[1], rect_a[2], rect_a[3], SWP_NOZORDER | SWP_NOACTIVATE);
    }
    app::scan(false);
    pump();
    assert_eq!(with_app(|a| a.embedded.get(&raw(renamed)).map(|e| e.key.clone())).flatten().as_deref(), Some("A"), "前回の位置で見分けられない");
    assert_ok("次の起動");
}

/// 題が変わるプラグインの窓（本体が言語ファイルで分離の窓の題を訳す）。2026-10-13 に本番で、英語で起動した回に
/// 「色空間ピッカー」が「Color Space Picker」という別のタブになり、日本語に戻すと、その灰色のタブが前に出たまま
/// 本物の窓が裏に回って見えなくなった
fn s_renamed_plugin_window() {
    let pane_of = |tabs: &[&str]| {
        let mut n = Node::default();
        for t in tabs {
            n.insert(Target::Root, t, Dock::Center);
        }
        n
    };
    let key_of = |p: HWND| with_app(|a| a.embedded.get(&raw(p)).map(|e| e.key.clone())).flatten();

    // 1 回目: 「P」をはめ込み、中の窓の手掛かりを覚える
    let mut hz = Harness::new(pane_of(&["Q", "P"]), None, &[("Q", false)]);
    let p = hz.add_plugin("P", "Pの中身", 1);
    app::scan(false);
    pump();
    assert_eq!(key_of(p).as_deref(), Some("P"));
    // 手掛かりが同じプラグインの窓がもう 1 枚あると、どちらか決められないので覚えない
    let twin = hz.add_plugin("T", "同じ中身", 2);
    let twin2 = hz.add_plugin("T2", "同じ中身", 3);
    let store = with_app(|a| {
        a.save();
        a.store.clone()
    })
    .unwrap();
    assert_eq!(store.fps.get("Static|Pの中身").map(String::as_str), Some("P"), "中の窓の手掛かりを覚えていない");
    assert!(!hz.is_embedded(twin) && !hz.is_embedded(twin2));
    assert_ok("題が変わる窓: 1 回目");
    drop(hz);

    // 2 回目（言語を変えた）: 題が「P-en」。前の起動で入った跡の灰色のタブ「P-en」が前に出ている
    let mut root = pane_of(&["Q", "P", "P-en"]);
    root.renumber();
    let mut hz = Harness::new(root, Some(store.clone()), &[("Q", false)]);
    assert_eq!(hz.active_of("Q").as_deref(), Some("P-en"));
    let p = hz.add_plugin("P-en", "Pの中身", 1);
    app::scan(false);
    pump();
    assert_eq!(key_of(p).as_deref(), Some("P"), "訳された題の窓を、中の窓の手掛かりで同じタブとして見分けられない");
    assert!(!hz.root().contains("P-en"), "跡の灰色のタブが残っている");
    assert_eq!(hz.active_of("Q").as_deref(), Some("P"));
    assert!(hz.visible(p), "窓が隠れたまま");
    assert_ok("題が変わる窓: 2 回目");
    drop(hz);

    // 3 回目: 見分けられない跡のタブ（窓の無いタブ）が前に出ている → 起動の後に、いちばん近い窓のあるタブを前に出す
    let mut root = pane_of(&["Q", "P", "ghost"]);
    root.renumber();
    let mut hz = Harness::new(root, Some(store), &[("Q", false)]);
    let p = hz.add_plugin("P", "Pの中身", 1);
    app::scan(false);
    pump();
    assert_eq!(hz.active_of("Q").as_deref(), Some("ghost"));
    assert!(!hz.visible(p), "裏のタブは隠れている（前提）");
    app::prefer_live_tabs();
    pump();
    assert_eq!(hz.active_of("Q").as_deref(), Some("P"), "灰色の前のタブを、窓のあるタブに譲らせていない");
    assert!(hz.visible(p), "窓が隠れたまま");
    assert!(hz.root().contains("ghost"), "見分けられないタブは消さない（灰色のまま残す）");
    // 前のタブに窓があれば何もしない
    app::prefer_live_tabs();
    pump();
    assert_eq!(hz.active_of("Q").as_deref(), Some("P"));
    assert_ok("題が変わる窓: 3 回目");
}

fn s_float_and_switch() {
    let hz = Harness::new(base_layout(), None, &BASE);
    // 別窓を開き、B を移す
    app::open_saved_or_new_float(true);
    pump();
    let float = with_app(|a| a.frames.iter().find(|f| f.kind == FrameKind::Float).map(|f| f.hwnd)).flatten().unwrap();
    let from = hz.root().pane_of("B").unwrap();
    app::move_tab("B", from, drag::Drop { frame: float, target: Target::Root, dock: Dock::Center });
    pump();
    assert_eq!(unsafe { GetParent(hz.panel("B")) }.ok(), Some(h(float)), "B が別窓に移っていない");
    assert_ok("別窓へ移す");
    // 別窓を閉じる → B は本体の分離の窓に戻る
    send(h(float), WM_CLOSE, 0, LPARAM(0));
    pump();
    assert!(!hz.is_embedded(hz.panel("B")));
    assert_ok("別窓を閉じる");

    // 配置を 2 つ保存して 30 回切り替える
    app::save_as("L1").unwrap();
    let a = hz.root().pane_of("A").unwrap();
    app::add_window(hz.panel("F"), hz.frame, Target::Pane(a), Dock::Bottom);
    pump();
    app::save_as("L2").unwrap();
    for i in 0..30 {
        app::switch_to(i % 2);
        pump();
        assert_ok(&format!("切り替え {i}"));
        let want_f = i % 2 == 1;
        assert_eq!(hz.is_embedded(hz.panel("F")), want_f, "切り替え {i} で F");
        assert!(host::cloaked().is_empty(), "切り替え {i} の後にクロークが残っている");
    }
}

/// 負荷: パネル 60 枚・区画 30 前後で、ランダムな操作を続ける
fn s_load() {
    let titles: Vec<String> = (0..60).map(|i| format!("P{i:02}")).collect();
    let specs: Vec<(&str, bool)> = titles.iter().map(|t| (t.as_str(), t.ends_with('7'))).collect();
    let hz = Harness::new(Node::default(), None, &specs);
    let mut seed: u64 = 0x1234_5678;
    let mut rnd = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n.max(1) as u64) as usize
    };
    // 1 枚ずつ、ランダムな区画の辺か中央へ足す
    for t in &titles {
        let panes: Vec<u64> = hz.root().panes().iter().map(|p| p.id).collect();
        let dock = if panes.len() < 30 { [Dock::Left, Dock::Right, Dock::Top, Dock::Bottom][rnd(4)] } else { Dock::Center };
        app::add_window(hz.panel(t), hz.frame, Target::Pane(panes[rnd(panes.len())]), dock);
    }
    pump();
    assert_ok("60 枚を足した");
    let started = Instant::now();
    let steps = 300;
    let popups = crate::menu::popups();
    for step in 0..steps {
        let root = hz.root();
        let keys = root.titles();
        match rnd(5) {
            0 => {
                // タブのクリック
                let k = &keys[rnd(keys.len())];
                if let Some(r) = with_app(|a| a.frames[0].tabs.iter().find(|t| &t.key == k).map(|t| t.rect)).flatten() {
                    hz.click(r.center());
                }
            }
            1 => {
                // タブを別の区画の辺へ（メッセージでドラッグ）
                let k = keys[rnd(keys.len())].clone();
                let target = keys[rnd(keys.len())].clone();
                if let Some(r) = with_app(|a| a.frames[0].tabs.iter().find(|t| t.key == k).map(|t| t.rect)).flatten() {
                    let dock = [Dock::Left, Dock::Right, Dock::Top, Dock::Bottom, Dock::Center][rnd(5)];
                    hz.drag(r.center(), hz.guide(&target, dock));
                }
            }
            2 => {
                // 区切りを動かす
                let sp = with_app(|a| a.frames[0].layout.splitters.clone()).unwrap();
                if !sp.is_empty() {
                    let s = sp[rnd(sp.len())];
                    let (cx, cy) = s.rect.center();
                    let d = rnd(200) as i32 - 100;
                    match s.axis {
                        model::Axis::Horizontal => hz.drag((cx, cy), (cx + d, cy)),
                        model::Axis::Vertical => hz.drag((cx, cy), (cx, cy + d)),
                    }
                }
            }
            3 => {
                // 外して入れ直す
                let k = keys[rnd(keys.len())].clone();
                app::remove_key(&k, None);
                pump();
                let panes: Vec<u64> = hz.root().panes().iter().map(|p| p.id).collect();
                app::add_window(hz.panel(&k), hz.frame, Target::Pane(panes[rnd(panes.len())]), Dock::Center);
            }
            _ => {
                // 本体が裏のタブを 1 枚前面に出す
                let k = keys[rnd(keys.len())].clone();
                unsafe {
                    let _ = SetWindowPos(hz.panel(&k), Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                }
            }
        }
        assert_ok(&format!("負荷 {step} 手目"));
        // 狭い区画でも、ボタンは 24x24 のまま。押せる幅の無いタブは載せない
        let bad = with_app(|a| {
            let m = frame::metrics(hz.frame);
            let f = &a.frames[0];
            f.buttons.iter().any(|b| b.rect.w() < m.button) || f.tabs.iter().any(|t| t.rect.is_empty())
        });
        assert_eq!(bad, Some(false), "負荷 {step} 手目: 狭い区画のボタンかタブ");
        assert_eq!(crate::menu::popups(), popups, "負荷 {step} 手目: タブを押したつもりがメニューのボタン");
    }
    let per = started.elapsed() / steps;
    let n_panes = hz.root().panes().len();
    eprintln!("負荷: 区画 {n_panes}・タブ 60 で 1 手 {per:?}、{}", check::summary_line());
    assert!(check::max_relayout() < Duration::from_millis(100), "並べ直しが遅い: 最大 {:?}", check::max_relayout());
    assert!(check::checks() > steps as u64, "後回しの自己点検が走っていない（{} 回）", check::checks());

    // 区切りのドラッグ 300 回分（マウスの移動 1 回ごとに並べ直す）
    let sp = with_app(|a| a.frames[0].layout.splitters[0]).unwrap();
    let (cx, cy) = sp.rect.center();
    let t = Instant::now();
    send(hz.frame, WM_LBUTTONDOWN, 1, lp(cx, cy));
    for i in 0..300 {
        let d = ((i % 100) as i32) - 50;
        match sp.axis {
            model::Axis::Horizontal => send(hz.frame, WM_MOUSEMOVE, 1, lp(cx + d, cy)),
            model::Axis::Vertical => send(hz.frame, WM_MOUSEMOVE, 1, lp(cx, cy + d)),
        }
    }
    send(hz.frame, WM_LBUTTONUP, 0, lp(cx, cy));
    let per_move = t.elapsed() / 300;
    eprintln!("負荷: 区切りのドラッグ 1 移動 {per_move:?}");
    assert!(per_move < Duration::from_millis(16), "区切りのドラッグが 1 フレームに収まらない: {per_move:?}");
    assert_ok("区切りのドラッグの後");
    // 画面の座標を使う所の確かめ（枠の位置）
    let mut o = POINT::default();
    unsafe {
        let _ = ClientToScreen(hz.frame, &mut o);
    }
    assert!(o.x < -10000, "テストの窓が画面の中に出ている");
}

fn button(frame: HWND, pane: u64, want: fn(&ButtonKind) -> bool) -> Option<Rect> {
    with_app(|a| a.frame(raw(frame))?.buttons.iter().find(|b| b.pane == pane && want(&b.kind)).map(|b| b.rect)).flatten()
}

fn is_close(k: &ButtonKind) -> bool {
    matches!(k, ButtonKind::Close(_))
}

fn previous_titles() -> Option<Vec<String>> {
    with_app(|a| a.store.previous.as_ref().map(|p| p.titles())).flatten()
}

fn banner() -> i32 {
    with_app(|a| a.frames[0].banner).unwrap()
}

/// 直前の配置（切り替え・× ・別窓の × の前に覚え、行き来できる）と、見出しのボタン
fn s_previous_and_buttons() {
    let hz = Harness::new(base_layout(), None, &BASE);
    assert!(previous_titles().is_none(), "起動の復元では書かない");
    app::restore_previous();
    pump();
    assert_eq!(hz.root().titles(), base_layout().titles(), "直前の配置が無いときは何もしない");

    // 区画ごとにメニューと広げるボタン、前のタブに ×。どれも 24x24 以上
    let panes: Vec<u64> = hz.root().panes().iter().map(|p| p.id).collect();
    let m = frame::metrics(hz.frame);
    assert!(m.button >= 24 * m.dpi as i32 / 96 && m.header >= 24 * m.dpi as i32 / 96);
    assert_eq!(m.gap, (8 * m.dpi as i32 + 48) / 96, "区切りの幅");
    for p in &panes {
        for want in [
            (|k: &ButtonKind| matches!(k, ButtonKind::Menu)) as fn(&ButtonKind) -> bool,
            |k| matches!(k, ButtonKind::Maximize),
            is_close,
        ] {
            let r = button(hz.frame, *p, want).expect("ボタンが無い");
            assert!(r.w() >= m.button && r.h() >= m.button, "{r:?}");
        }
        assert!(button(hz.frame, *p, |k| matches!(k, ButtonKind::TabList)).is_none(), "収まるのに一覧のボタン");
    }

    // メニューのボタンと、区画の空いた所の右クリックはメニューを出す
    let before = crate::menu::popups();
    hz.click(button(hz.frame, panes[0], |k| matches!(k, ButtonKind::Menu)).unwrap().center());
    assert_eq!(crate::menu::popups(), before + 1, "メニューのボタン");

    // × の上で押して外で離すと何もしない。同じ × の上で離すと外れる
    let a = hz.root().pane_of("A").unwrap();
    let x = button(hz.frame, a, is_close).unwrap().center();
    hz.drag(x, (x.0, x.1 + 100));
    assert!(hz.root().contains("A"));
    hz.click(x);
    assert!(!hz.root().contains("A") && !hz.is_embedded(hz.panel("A")), "× で外れない");
    assert!(previous_titles().unwrap().contains(&"A".to_string()), "外す前の配置を覚えていない");
    assert_ok("× で外す");

    // 戻す → 戻す前（A の無い配置）が次の直前の配置になる
    send(hz.frame, app::WM_APP_RESTORE, 0, LPARAM(0));
    pump();
    assert!(hz.root().contains("A") && hz.is_embedded(hz.panel("A")), "直前の配置に戻らない");
    assert!(!previous_titles().unwrap().contains(&"A".to_string()));
    assert_ok("直前の配置に戻す");
    app::restore_previous();
    pump();
    assert!(!hz.root().contains("A"), "もう 1 回で行き来できない");
    app::restore_previous();
    pump();
    assert!(hz.root().contains("A"));
    assert!(store::load(&store_file()).store.previous.is_some(), "直前の配置がファイルに無い");

    // 別窓の × の直前を覚える
    app::open_saved_or_new_float(true);
    pump();
    let float = with_app(|a| a.frames.iter().find(|f| f.kind == FrameKind::Float).map(|f| f.hwnd)).flatten().unwrap();
    let from = hz.root().pane_of("B").unwrap();
    app::move_tab("B", from, drag::Drop { frame: float, target: Target::Root, dock: Dock::Center });
    pump();
    send(h(float), WM_CLOSE, 0, LPARAM(0));
    pump();
    let prev = with_app(|a| a.store.previous.clone()).flatten().unwrap();
    assert_eq!(prev.windows.len(), 1, "閉じる前の別窓を覚えていない");
    assert_eq!(prev.windows[0].root.titles(), vec!["B"]);
    app::restore_previous();
    pump();
    assert_eq!(with_app(|a| a.frames.len()), Some(2), "別窓が戻らない");
    assert!(hz.is_embedded(hz.panel("B")));
    assert_ok("別窓を戻す");

    // 配置の切り替えの直前も覚える
    let before = hz.root().titles();
    app::save_as("切り替え先").unwrap();
    app::remove_key("C", None);
    pump();
    app::switch_to(0);
    pump();
    assert!(!previous_titles().unwrap().contains(&"C".to_string()));
    assert_eq!(hz.root().titles(), before);

    // 本体が閉じる途中は書かない
    let kept = previous_titles();
    send(hz.main, WM_CLOSE, 0, LPARAM(0));
    app::remember_previous_for_test();
    assert_eq!(previous_titles(), kept);
    pump_for(1400);

    // 広げるボタンと、ボタンの上の 2 回押し（ダブルクリック）
    let a = hz.root().pane_of("A").unwrap();
    let max = button(hz.frame, a, |k| matches!(k, ButtonKind::Maximize)).unwrap().center();
    hz.click(max);
    assert_eq!(with_app(|x| x.frames[0].maximized), Some(Some(a)));
    assert_ok("広げるボタン");
    let max = button(hz.frame, a, |k| matches!(k, ButtonKind::Maximize)).unwrap().center();
    hz.click(max);
    assert_eq!(with_app(|x| x.frames[0].maximized), Some(None), "広げた区画を戻す");
    // 戻した配置でも、広げたときのボタンの位置（枠の右上）には右上の区画のボタンがある。
    // そこの 2 回押し（1 回目の押下と、続く WM_LBUTTONDBLCLK）は、広げて戻す
    hz.click(max);
    assert!(with_app(|x| x.frames[0].maximized).flatten().is_some(), "1 回目の押下で広げる");
    send(hz.frame, WM_LBUTTONDBLCLK, 1, lp(max.0, max.1));
    send(hz.frame, WM_LBUTTONUP, 0, lp(max.0, max.1));
    pump();
    assert_eq!(with_app(|x| x.frames[0].maximized), Some(None), "2 回押しで 2 回切り替わる");
    assert_ok("広げるボタンの 2 回押し");

    // 裏のタブのダブルクリックでは外れない
    let c = hz.tab_rect("C");
    if hz.root().contains("C") {
        hz.click(c.center());
        send(hz.frame, WM_LBUTTONDBLCLK, 1, lp(c.center().0, c.center().1));
        send(hz.frame, WM_LBUTTONUP, 0, lp(c.center().0, c.center().1));
        pump();
        assert!(hz.root().contains("C"));
    }
}

/// 今の配置の内容（区画の番号を除く）
fn current_set() -> store::LayoutSet {
    with_app(|a| a.current_set()).unwrap()
}

fn history() -> Vec<store::Named> {
    with_app(|a| a.store.history.clone()).unwrap()
}

/// 配置の履歴（v0.7.0）: 6 回の操作で 5 件、右クリックの子メニューから選んで戻す
fn s_layout_history() {
    let hz = Harness::new(base_layout(), None, &BASE);
    app::scan(false);
    pump();
    menu::show(hz.frame, 5, 5);
    assert_eq!(menu::last_history_menu(), Some((true, Vec::new())), "履歴が無い間は灰色");

    // 操作を 6 回続ける（タブを外す 5 回と、別窓を閉じる 1 回）
    for t in ["A", "B", "C", "D", "E"] {
        app::remove_key(t, None);
        pump();
    }
    let float = app::open_float(None, Node::default()).unwrap();
    pump();
    app::close_float(raw(float));
    pump();
    let list = history();
    let names: Vec<&str> = list.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, [store::OP_CLOSE_FLOAT, "「E」を外す前", "「D」を外す前", "「C」を外す前", "「B」を外す前"]);
    assert!(!list[4].layout.titles().contains(&"A".to_string()), "いちばん古い項目が捨てられていない");
    let file = store::load(&store_file()).store;
    assert_eq!(file.history.len(), store::HISTORY_MAX, "履歴がファイルに無い");
    assert!(file.previous.unwrap().same_content(&list[0].layout), "previous が履歴の先頭でない");

    // 子メニューの 3 番目を選ぶ
    let before = current_set();
    let third = list[2].layout.clone();
    menu::choose_next(menu::ID_HISTORY + 2);
    menu::show(hz.frame, 5, 5);
    pump();
    let (grayed, items) = menu::last_history_menu().unwrap();
    assert!(!grayed && items.len() == 5, "{items:?}");
    assert_eq!(items[2], "「D」を外す前: D、E");
    assert!(current_set().same_content(&third), "3 番目の配置にならない");
    assert!(hz.is_embedded(hz.panel("D")) && hz.is_embedded(hz.panel("E")));
    let after = history();
    assert_eq!(after.len(), 5);
    assert_eq!(after[0].name, store::OP_RESTORE);
    assert!(after[0].layout.same_content(&before), "戻す前の配置が先頭でない");
    assert!(!after.iter().any(|n| n.layout.same_content(&third)), "選んだ項目が履歴に残っている");
    assert_ok("履歴の 3 番目");

    // 直前へ戻すと、選ぶ前になる
    app::restore_previous();
    pump();
    assert!(current_set().same_content(&before), "選ぶ前の配置にならない");
    assert!(history()[0].layout.same_content(&third));
    assert_eq!(history().len(), 5);
    assert_ok("履歴から直前へ戻す");

    // 番号の外は何もしない
    app::restore_history(store::HISTORY_MAX);
    pump();
    assert!(current_set().same_content(&before));

    // 本体が閉じる途中は足さない
    let kept = serde_json::to_string(&history()).unwrap();
    send(hz.main, WM_CLOSE, 0, LPARAM(0));
    app::remember_previous_for_test();
    assert_eq!(serde_json::to_string(&history()).unwrap(), kept);
    pump_for(1400);
}

/// v0.7.1: 交互の切り替えで履歴が重複しないこと、まとめて取り込むのは表示中の窓だけであること
fn s_history_dedupe_and_visible_gather() {
    let mut hz = Harness::new(base_layout(), None, &BASE);
    app::scan(false);
    pump();
    // 2 つの配置を交互に切り替える
    app::save_as("一").unwrap();
    app::remove_key("A", None);
    pump();
    app::save_as("二").unwrap();
    for i in [0, 1, 0, 1, 0, 1] {
        app::switch_to(i);
        pump();
    }
    let list = history();
    assert_eq!(list.len(), 2, "同じ配置が重なっている: {:?}", list.iter().map(|n| &n.name).collect::<Vec<_>>());
    assert!(!list[0].layout.same_content(&list[1].layout));
    assert_eq!(list[0].name, store::OP_SWITCH);
    assert_ok("交互の切り替え");

    // 配置に無い分離の窓は F（と、外した A）。両方を非表示にすると「すべて取り込む」は灰色
    let (a, f) = (hz.panel("A"), hz.panel("F"));
    unsafe {
        let _ = ShowWindow(a, SW_HIDE);
        let _ = ShowWindow(f, SW_HIDE);
    }
    pump();
    let at = hz.pane_body("D").center();
    menu::show(hz.frame, at.0, at.1);
    assert_eq!(menu::last_add_all_grayed(), Some(true), "表示中の窓が無いのに灰色でない");

    // 表示中の窓を足すと選べる。取り込むのはその窓だけ
    let g = hz.add_panel("G", false, 7);
    pump();
    menu::choose_next(menu::ID_ADD_ALL);
    menu::show(hz.frame, at.0, at.1);
    pump();
    assert_eq!(menu::last_add_all_grayed(), Some(false));
    assert!(hz.is_embedded(g) && hz.root().pane_of("G") == hz.root().pane_of("D"), "表示中の窓を取り込まない");
    for (t, w) in [("A", a), ("F", f)] {
        assert!(!hz.is_embedded(w) && !hz.root().contains(t), "非表示の窓 {t} を取り込んだ");
    }
    // 直に呼んでも非表示の窓は取り込まない
    app::add_all(&[f], hz.frame, hz.root().pane_of("D"));
    pump();
    assert!(!hz.is_embedded(f) && !hz.root().contains("F"));
    assert_ok("表示中の窓だけを取り込む");
}

/// 区切り: ダブルクリックで半分ずつ、ドラッグ中の Esc で始めたときの形へ、マウスを載せると色が変わる
fn s_splitter_halve_and_escape() {
    let hz = Harness::new(base_layout(), None, &BASE);
    let split = || with_app(|a| *a.frames[0].layout.splitters.iter().find(|s| s.axis == model::Axis::Vertical).unwrap()).unwrap();
    let sizes = || (hz.pane_body("A").h(), hz.pane_body("D").h());
    let sp = split();
    let (cx, cy) = sp.rect.center();

    send(hz.frame, WM_MOUSEMOVE, 0, lp(cx, cy));
    assert_eq!(with_app(|a| a.hover_splitter).flatten(), Some((raw(hz.frame), sp.id)), "載せた区切り");
    send(hz.frame, frame_leave(), 0, LPARAM(0));
    assert_eq!(with_app(|a| a.hover_splitter).flatten(), None);
    assert!(!with_app(|a| a.user_touched).unwrap(), "載せただけでは操作にしない");

    // ドラッグ中は枠が焦点を持ち、Esc は WM_KEYDOWN で受ける。離すと元の焦点へ戻る
    let before = sizes();
    unsafe {
        let _ = SetFocus(Some(hz.panel("D")));
    }
    send(hz.frame, WM_LBUTTONDOWN, 1, lp(cx, cy));
    assert_eq!(unsafe { GetFocus() }, hz.frame, "ドラッグの始めに焦点を移さない");
    send(hz.frame, WM_MOUSEMOVE, 1, lp(cx, cy + 150));
    assert_ne!(sizes(), before);
    // 焦点が枠にある間は、キーの状態では取り消さない（二重に働かない）
    frame::set_test_esc(true);
    pump_for(100);
    send(hz.frame, WM_MOUSEMOVE, 1, lp(cx, cy + 150));
    frame::set_test_esc(false);
    assert_ne!(sizes(), before);
    send(hz.frame, WM_KEYDOWN, 0x1B, LPARAM(0));
    assert_eq!(sizes(), before, "Esc のキーで取り消せない");
    assert!(!frame::drag_timer_running());
    assert_eq!(unsafe { GetFocus() }, hz.frame, "Esc を離すまでは焦点を持つ");
    send(hz.frame, WM_KEYUP, 0x1B, LPARAM(0));
    assert_eq!(unsafe { GetFocus() }, hz.panel("D"), "焦点が戻らない");
    send(hz.frame, WM_LBUTTONUP, 0, lp(cx, cy + 150));
    pump();
    assert_eq!(sizes(), before);

    // 焦点を移せていないドラッグの Esc（マウスは動かさない）: タイマーが拾う
    send(hz.frame, WM_LBUTTONDOWN, 1, lp(cx, cy));
    assert!(frame::drag_timer_running());
    send(hz.frame, WM_MOUSEMOVE, 1, lp(cx, cy + 150));
    assert_ne!(sizes(), before);
    unsafe {
        let _ = SetFocus(Some(hz.panel("D")));
    }
    frame::set_test_esc(true);
    pump_for(150);
    frame::set_test_esc(false);
    assert_eq!(sizes(), before, "Esc で始めたときの形に戻らない");
    assert!(matches!(with_app(|a| matches!(a.mouse, Mouse::None)), Some(true)));
    assert!(!frame::drag_timer_running(), "タイマーが残っている");
    send(hz.frame, WM_LBUTTONUP, 0, lp(cx, cy + 150));
    pump();
    assert_eq!(sizes(), before);
    assert_ok("区切りのドラッグを Esc で取り消す");

    // タブのドラッグ中の Esc
    let d = hz.tab_rect("D").center();
    let root = hz.root().titles();
    send(hz.frame, WM_LBUTTONDOWN, 1, lp(d.0, d.1));
    let focus = unsafe { GetFocus() };
    assert_ne!(focus, hz.frame, "押しただけでは焦点を奪わない");
    let to = hz.guide("A", Dock::Right);
    send(hz.frame, WM_MOUSEMOVE, 1, lp(to.0, to.1));
    assert_eq!(unsafe { GetFocus() }, hz.frame, "タブのドラッグで焦点を移さない");
    send(hz.frame, WM_KEYDOWN, 0x1B, LPARAM(0));
    send(hz.frame, WM_KEYUP, 0x1B, LPARAM(0));
    assert_eq!(unsafe { GetFocus() }, focus, "焦点が戻らない");
    send(hz.frame, WM_LBUTTONUP, 0, lp(to.0, to.1));
    pump();
    assert_eq!(hz.root().titles(), root);
    assert_eq!(hz.root().pane_of("D"), hz.root().pane_of("E"), "取り消したのに動いた");
    assert!(!frame::drag_timer_running());
    assert_ok("タブのドラッグを Esc で取り消す");

    // ダブルクリックで半分ずつにして保存
    unsafe {
        let _ = SetFocus(Some(hz.panel("D")));
    }
    hz.drag((cx, cy), (cx, cy + 150));
    assert!(!frame::drag_timer_running(), "離したらタイマーを止める");
    assert_eq!(unsafe { GetFocus() }, hz.panel("D"), "ドラッグの後に焦点が戻らない");
    let (cx, cy) = split().rect.center();
    hz.click((cx, cy));
    send(hz.frame, WM_LBUTTONDBLCLK, 1, lp(cx, cy));
    send(hz.frame, WM_LBUTTONUP, 0, lp(cx, cy));
    pump();
    let sp = split();
    let upper = sp.rect.t - sp.span.t;
    let lower = sp.span.b - sp.rect.b;
    assert!((upper - lower).abs() <= 1, "半分ずつでない: {upper} {lower}");
    assert_eq!(with_app(|a| a.frames[0].maximized), Some(None), "区切りのダブルクリックで区画が広がった");
    match store::load(&store_file()).store.current.main {
        Node::Split(s) => assert!((s.ratio - 0.5).abs() < 0.01, "保存した割合 {}", s.ratio),
        other => panic!("{other:?}"),
    }
    assert_ok("区切りのダブルクリック");
}

fn frame_leave() -> u32 {
    windows::Win32::UI::Controls::WM_MOUSELEAVE
}

/// 保存の失敗の帯と、省略されたタブのツールチップ、タブの一覧
fn s_save_failure_and_overflow() {
    let hz = Harness::new(base_layout(), None, &BASE);
    assert_eq!(banner(), 0);
    let full = hz.pane_body("D").b;
    // ファイルの下には書けない
    std::fs::create_dir_all(test_dir()).unwrap();
    let blocker = test_dir().join("blocker");
    std::fs::write(&blocker, "x").unwrap();
    with_app(|a| a.store_path = blocker.join("layouts.json"));
    let e = app::save_as("失敗する").unwrap_err();
    assert!(e.contains("配置を保存できません") && e.contains("layouts.json") && e.contains("確かめてください"), "{e}");
    assert!(app::overwrite(0).is_err());
    pump();
    let m = frame::metrics(hz.frame);
    assert_eq!(banner(), m.banner, "帯が出ない");
    assert_eq!(hz.pane_body("D").b, full - m.banner, "区画が帯の分だけ縮まない");
    let (n, texts) = tooltip::registered(hz.frame);
    assert!(n == texts.len() && texts.iter().any(|t| t.contains("配置を保存できません")), "{n} {texts:?}");
    assert_ok("保存の失敗");
    with_app(|a| a.store_path = store_file());
    app::save_as("成功する").unwrap();
    pump();
    assert_eq!(banner(), 0, "成功で帯が消えない");
    assert_eq!(hz.pane_body("D").b, full);
    assert_eq!(tooltip::registered(hz.frame).0, 0);
    assert_ok("保存の成功");
    drop(hz);

    // 長い名前のタブ 30 枚: 一覧のボタンが出て、選ぶと見える位置へ送る。省略したタブはツールチップに全文
    let titles: Vec<String> = (0..30).map(|i| format!("とても長い名前のパネル その {i:02}")).collect();
    let mut root = Node::default();
    for t in &titles {
        root.insert(Target::Root, t, Dock::Center);
    }
    let pane = root.pane_of(&titles[0]).unwrap();
    root.set_active(pane, 0);
    let hz = Harness::new(root, None, &[]);
    let pane = hz.root().pane_of(&titles[0]).unwrap();
    let list = button(hz.frame, pane, |k| matches!(k, ButtonKind::TabList)).expect("一覧のボタンが無い");
    assert!(button(hz.frame, pane, |k| matches!(k, ButtonKind::Menu)).is_some_and(|r| r.l >= list.r), "メニューのボタンの幅が残らない");
    let tabs = with_app(|a| a.frames[0].tabs.clone()).unwrap();
    assert!(tabs.iter().all(|t| t.rect.r <= list.l), "タブがボタンに重なる");
    assert!(tabs.iter().any(|t| t.truncated));
    let (n, texts) = tooltip::registered(hz.frame);
    assert_eq!(n, tabs.iter().filter(|t| t.truncated).count(), "ツールチップの数");
    assert!(texts.contains(&titles[0]));
    for i in [29, 0, 15] {
        app::select_tab(raw(hz.frame), pane, i);
        pump();
        let tabs = with_app(|a| a.frames[0].tabs.clone()).unwrap();
        let t = tabs.iter().find(|t| t.index == i).unwrap_or_else(|| panic!("タブ {i} が見えない"));
        assert!(button(hz.frame, pane, is_close).is_some_and(|r| r.r == t.rect.r), "タブ {i} が右端まで見えていない");
    }
    // 送って見えなくしてから、同じタブを選び直すと戻る
    app::select_tab(raw(hz.frame), pane, 29);
    pump();
    let hd = with_app(|a| a.frames[0].layout.pane_box(pane).map(|p| p.header)).flatten().unwrap();
    let seen = || with_app(|a| a.frames[0].tabs.iter().any(|t| t.index == 29)).unwrap();
    for _ in 0..100 {
        app::scroll_tabs(hz.frame, hd.l + 1, hd.t + 1, 120);
    }
    pump();
    assert!(!seen(), "左端まで送っても右端のタブが見えている");
    app::select_tab(raw(hz.frame), pane, 29);
    pump();
    assert!(seen(), "同じタブを選び直しても送られない");
    assert_ok("タブの一覧");
}

/// 編集メニューの区画の操作と、保存した配置の名前の変更・並べ替え、分離した窓の取り込み、起動の後の操作
fn s_pane_ops_and_saved() {
    let hz = Harness::new(base_layout(), None, &BASE);
    let op = |o: PaneOp| {
        send(hz.frame, app::WM_APP_PANE_OP, o as usize, LPARAM(0));
        pump();
    };
    // 対象が無ければ何もしない
    unsafe {
        let _ = SetFocus(None);
    }
    let before = hz.root().titles();
    op(PaneOp::NextTab);
    assert_eq!(hz.root().titles(), before);
    assert_eq!(hz.active_of("B").as_deref(), Some("B"));
    // 最後に押した区画（見出しの空いた所）
    let b = hz.tab_rect("C");
    hz.click((b.r + 20, b.center().1));
    unsafe {
        let _ = SetFocus(None);
    }
    op(PaneOp::NextTab);
    assert_eq!(hz.active_of("B").as_deref(), Some("C"));
    assert!(hz.visible(hz.panel("C")));
    unsafe {
        let _ = SetFocus(None);
    }
    op(PaneOp::PrevTab);
    assert_eq!(hz.active_of("B").as_deref(), Some("B"));
    // キーの焦点がある窓の区画が先
    unsafe {
        let _ = SetFocus(Some(hz.panel("D")));
    }
    op(PaneOp::NextTab);
    assert_eq!(hz.active_of("D").as_deref(), Some("E"));
    assert_eq!(hz.active_of("B").as_deref(), Some("B"));
    unsafe {
        let _ = SetFocus(Some(hz.panel("A")));
    }
    op(PaneOp::Maximize);
    assert!(!hz.visible(hz.panel("B")), "区画を広げていない");
    op(PaneOp::Maximize);
    assert!(hz.visible(hz.panel("B")));
    unsafe {
        let _ = SetFocus(Some(hz.panel("A")));
    }
    op(PaneOp::MoveToNextPane);
    assert_eq!(hz.root().pane_of("A"), hz.root().pane_of("B"), "次の区画へ移らない");
    assert_eq!(hz.active_of("A").as_deref(), Some("A"));
    assert_ok("区画の操作");

    // 保存した配置の名前の変更と並べ替え
    for n in ["一", "二", "三"] {
        app::save_as(n).unwrap();
    }
    let names = || with_app(|a| a.store.saved.iter().map(|n| n.name.clone()).collect::<Vec<_>>()).unwrap();
    assert!(app::rename_saved(0, "二").unwrap_err().contains("「二」"));
    assert_eq!(with_app(|_| app::rename_saved(0, "借りている間")).unwrap().unwrap_err(), "今は変えられません");
    app::rename_saved(0, "壱").unwrap();
    // 番号がずれていても名前で探し直す
    assert_eq!(app::find_saved("壱", 0), Some(0));
    assert_eq!(app::find_saved("三", 0), Some(2));
    assert_eq!(app::find_saved("無い", 0), None);
    app::move_saved(0, false);
    app::move_saved(2, true);
    assert_eq!(names(), ["二", "三", "壱"]);
    assert_eq!(store::load(&store_file()).store.saved.iter().map(|n| n.name.clone()).collect::<Vec<_>>(), ["二", "三", "壱"]);

    // 分離している窓をまとめて取り込む（灰色のタブを埋めずに、全部を足す）
    let mut hz = hz;
    let g = hz.add_panel("G", false, 7);
    let f = hz.panel("F");
    let pane = hz.root().pane_of("D").unwrap();
    app::add_all(&[f, g], hz.frame, Some(pane));
    pump();
    assert!(hz.is_embedded(f) && hz.is_embedded(g));
    assert!(hz.root().pane_of("F") == Some(pane) && hz.root().pane_of("G") == Some(pane));
    assert_ok("まとめて取り込む");

    // 名前の入力の窓: 空の間は OK を押せず、Enter でも閉じない
    let dlg = menu::create_input_dialog(hz.main, "テスト", "").unwrap();
    unsafe {
        let ok = GetDlgItem(Some(dlg), menu::ID_OK).unwrap();
        let edit = GetDlgItem(Some(dlg), menu::ID_EDIT).unwrap();
        assert!(!IsWindowEnabled(ok).as_bool(), "空なのに OK が押せる");
        send(dlg, WM_COMMAND, menu::ID_OK as usize, LPARAM(0));
        assert!(!menu::input_finished(), "空のまま閉じた");
        let _ = SetWindowTextW(edit, w!("   "));
        assert!(!IsWindowEnabled(ok).as_bool());
        let _ = SetWindowTextW(edit, w!("名前"));
        assert!(IsWindowEnabled(ok).as_bool(), "打っても OK が押せない");
        send(dlg, WM_COMMAND, menu::ID_OK as usize, LPARAM(0));
        assert!(menu::input_finished());
    }
    menu::destroy_input_dialog(dlg);

    // 使い方の窓: 2 回開いても 1 枚。Esc と × で閉じる。枠の操作は止めない
    help::show(hz.main);
    let w1 = help::current().expect("使い方の窓が開かない");
    help::show(hz.main);
    assert_eq!(help::current(), Some(w1));
    unsafe {
        assert!(IsWindowEnabled(hz.main).as_bool(), "モーダルになっている");
    }
    send(w1, WM_KEYDOWN, 0x1B, LPARAM(0));
    assert!(help::current().is_none(), "Esc で閉じない");
    help::show(hz.main);
    send(help::current().unwrap(), WM_CLOSE, 0, LPARAM(0));
    assert!(help::current().is_none());
}

/// 起動の後に利用者が枠を操作したら、タブを自動で切り替えない
fn s_user_touched() {
    let mut root = Node::default();
    for t in ["ghost", "A"] {
        root.insert(Target::Root, t, Dock::Center);
    }
    root.insert(Target::Root, "B", Dock::Right);
    let pane = root.pane_of("ghost").unwrap();
    root.set_active(pane, 0);
    for how in 0..3 {
        let mut r = root.clone();
        r.renumber();
        let mut store = Store::default();
        store.saved.push(store::Named { name: "同じ".into(), layout: store::LayoutSet { main: r.clone(), windows: Vec::new() } });
        let hz = Harness::new(r, Some(store), &[("A", false), ("B", false)]);
        assert!(!with_app(|a| a.user_touched).unwrap());
        match how {
            0 => hz.click(hz.tab_rect("B").center()),
            1 => app::switch_to(0),
            _ => {
                let sp = with_app(|a| a.frames[0].layout.splitters[0]).unwrap();
                let (cx, cy) = sp.rect.center();
                hz.drag((cx, cy), (cx + 40, cy));
            }
        }
        pump();
        app::prefer_live_tabs();
        pump();
        assert_eq!(hz.active_of("ghost").as_deref(), Some("ghost"), "操作 {how} の後に自動で切り替えた");
    }
}

/// 全画面に出している (全画面の窓, はめ込みの窓)
fn full() -> Option<(isize, isize)> {
    with_app(|a| a.fullscreen.as_ref().map(|f| (f.hwnd, f.panel))).flatten()
}

fn marked() -> Vec<String> {
    with_app(|a| {
        a.frames
            .iter()
            .flat_map(|f| f.root.panes().into_iter().filter(|p| p.play_fullscreen).map(|p| p.tabs.join(",")).collect::<Vec<_>>())
            .collect()
    })
    .unwrap()
}

fn topmost(win: isize) -> bool {
    unsafe { GetWindowLongPtrW(h(win), GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 }
}

fn play(state: EditState) {
    fullscreen::on_state(state);
    pump();
}

/// 再生の間の全画面（v0.6.0）。全画面の窓は画面の外の矩形（`fullscreen::TEST_MONITOR`）に出る
fn s_play_fullscreen() {
    let hz = Harness::new(base_layout(), None, &BASE);
    app::scan(false);
    pump();
    let (a, b, c) = (hz.panel("A"), hz.panel("B"), hz.panel("C"));

    // 印が無ければ、再生しても何もしない
    play(EditState::Preview);
    assert!(full().is_none());
    play(EditState::Edit);

    // 印は配置の中で 1 区画だけ。もう一度で外れる
    let pane_b = hz.root().pane_of("B").unwrap();
    let pane_d = hz.root().pane_of("D").unwrap();
    app::toggle_play_fullscreen(raw(hz.frame), pane_d);
    assert_eq!(marked(), ["D,E"]);
    app::toggle_play_fullscreen(raw(hz.frame), pane_b);
    assert_eq!(marked(), ["B,C"]);
    app::toggle_play_fullscreen(raw(hz.frame), pane_b);
    assert!(marked().is_empty());
    let plain = std::fs::read_to_string(store_file()).unwrap();
    assert!(!plain.contains("\"play_fullscreen\": true"), "外した印が残っている");
    app::toggle_play_fullscreen(raw(hz.frame), pane_b);
    let loaded = store::load(&store_file()).store.current.main;
    let saved_marks: Vec<String> = loaded.panes().iter().filter(|p| p.play_fullscreen).map(|p| p.tabs.join(",")).collect();
    assert_eq!(saved_marks, ["B,C"], "印が保存されていない");

    // 入る
    let body = hz.pane_body("B");
    let keys = with_app(|a| a.all_keys()).unwrap();
    app::remember_previous_for_test();
    let previous = serde_json::to_string(&with_app(|a| a.store.previous.clone()).unwrap()).unwrap();
    play(EditState::Preview);
    let (win, panel) = full().expect("全画面にならない");
    assert_eq!(panel, raw(b));
    let m = fullscreen::TEST_MONITOR;
    unsafe {
        assert_eq!(GetParent(b).ok(), Some(h(win)));
        assert_eq!(GetWindow(h(win), GW_OWNER).ok(), Some(hz.main), "所有者がメイン窓でない");
        assert!(topmost(win), "本体が前面なのに最前面でない");
        let mut r = RECT::default();
        let _ = GetWindowRect(b, &mut r);
        assert_eq!((r.left, r.top, r.right, r.bottom), (m.left, m.top, m.right, m.bottom), "モニターいっぱいでない");
        assert!(IsWindowVisible(b).as_bool());
        assert_eq!(GetFocus(), b, "焦点がはめ込んだ窓に無い");
    }
    assert_ok("全画面の間");
    assert_eq!(fullscreen::TEST_MONITOR_OF.with(|c| c.get()), raw(hz.frame), "モニターを印の区画の枠から取っていない");

    // 別のアプリへ移ると最前面を外し、本体へ戻ると最前面に戻す
    fullscreen::TEST_OURS.with(|c| c.set(false));
    send(h(win), WM_ACTIVATEAPP, 0, LPARAM(0));
    pump();
    assert!(!topmost(win), "別のアプリへ移っても最前面のまま");
    assert!(full().is_some());
    fullscreen::TEST_OURS.with(|c| c.set(true));
    send(h(win), WM_ACTIVATEAPP, 1, LPARAM(0));
    pump();
    assert!(topmost(win), "戻っても最前面にならない");

    // 全画面の窓は配置にも「直前の配置」にも入らない
    app::save();
    let (set, frames) = with_app(|a| (a.current_set(), a.frames.len())).unwrap();
    assert!(set.windows.is_empty() && frames == 1);
    assert_eq!(set.main.titles(), keys);
    assert_eq!(serde_json::to_string(&with_app(|a| a.store.previous.clone()).unwrap()).unwrap(), previous);

    // 並べ直し・本体が出しに来る・本体が動かしに来る: 全画面の区画は動かない
    let before = moved(b);
    app::relayout_all();
    app::bring_to_front(raw(c), 1);
    pump();
    assert_eq!(hz.active_of("B").as_deref(), Some("B"), "全画面の区画のタブが切り替わった");
    assert_eq!(moved(b), before, "並べ直しで全画面の窓が動いた");
    unsafe {
        let _ = SetWindowPos(b, None, 5, 5, 100, 100, SWP_NOZORDER | SWP_NOACTIVATE);
        let mut r = RECT::default();
        let _ = GetWindowRect(b, &mut r);
        assert_eq!((r.right - r.left, r.bottom - r.top), (m.right - m.left, m.bottom - m.top), "本体の移動を押し返せない");
    }
    // 同じ合図がもう一度来ても作り直さない
    play(EditState::Preview);
    assert_eq!(full(), Some((win, panel)));

    // 停止で戻る
    let back = |ctx: &str| {
        assert!(full().is_none(), "{ctx}: 戻っていない");
        unsafe {
            assert_eq!(GetParent(b).ok(), Some(hz.frame), "{ctx}: 親が枠でない");
        }
        assert_eq!(hz.rect_in_frame(b), (body.l, body.t, body.w(), body.h()), "{ctx}: 区画の位置でない");
        assert!(hz.visible(b), "{ctx}: 隠れたまま");
        assert_ok(ctx);
    };
    play(EditState::Edit);
    back("停止");
    unsafe {
        assert!(!IsWindow(Some(h(win))).as_bool(), "全画面の窓が残っている");
        assert_eq!(GetFocus(), b, "戻した後の焦点");
    }

    // Esc（はめ込んだ窓に届くキー）。再生が続く間は入り直さず、次の再生でまた入る
    play(EditState::Preview);
    assert!(full().is_some());
    send(b, WM_KEYDOWN, 0x1B, LPARAM(0));
    pump();
    back("Esc");
    play(EditState::Preview);
    assert!(full().is_none(), "同じ再生の間に入り直した");
    play(EditState::Edit);
    play(EditState::Preview);
    assert!(full().is_some(), "次の再生で入らない");
    // Esc（焦点が子の窓にある場合のための、キーの状態の見回り）
    frame::set_test_esc(true);
    pump_for(150);
    frame::set_test_esc(false);
    back("Esc の見回り");

    // 全画面の窓を閉じる操作（Alt+F4）も Esc と同じ動き
    play(EditState::Edit);
    play(EditState::Preview);
    let (closing, _) = full().expect("全画面にならない");
    send(h(closing), WM_CLOSE, 0, LPARAM(0));
    pump();
    back("閉じる操作");
    play(EditState::Preview);
    assert!(full().is_none(), "閉じた後、同じ再生の間に入り直した");

    // 本体がモーダルの窓を出したら戻る（焦点は奪わない）
    play(EditState::Edit);
    play(EditState::Preview);
    assert!(full().is_some());
    unsafe {
        let _ = EnableWindow(hz.main, false);
    }
    pump_for(150);
    let returned = full().is_none();
    unsafe {
        let _ = EnableWindow(hz.main, true);
    }
    assert!(returned, "モーダルで戻らない");
    back("モーダル");

    // 出力では入らない。全画面の間に出力になったら戻る
    play(EditState::Edit);
    play(EditState::Save);
    assert!(full().is_none(), "出力で全画面になった");
    play(EditState::Edit);
    play(EditState::Preview);
    play(EditState::Save);
    back("出力");
    play(EditState::Edit);

    // 裏の区画を広げて隠れていても入り、戻ると隠れる
    let pane_a = hz.root().pane_of("A").unwrap();
    frame::toggle_maximize(hz.frame, pane_a);
    pump();
    play(EditState::Preview);
    assert!(full().is_some() && hz.visible(b));
    play(EditState::Edit);
    assert!(!hz.visible(b), "隠れた区画の窓が出たまま");
    assert_ok("広げた区画の裏");
    frame::toggle_maximize(hz.frame, pane_a);
    pump();

    // 前のタブに窓が無ければ何もしない
    with_app(|a| a.frames[0].root.insert(Target::Pane(pane_b), "窓の無いタブ", Dock::Center));
    app::relayout(hz.frame);
    play(EditState::Preview);
    assert!(full().is_none(), "窓の無いタブで全画面になった");
    play(EditState::Edit);
    app::remove_key("窓の無いタブ", None);
    app::select_tab(raw(hz.frame), pane_b, 0);
    pump();

    // 本体の終了の前に戻し、本体の分離の窓にして保存する。取り消されたら、はめ込み直す
    play(EditState::Preview);
    let (win, _) = full().unwrap();
    send(hz.main, WM_CLOSE, 0, LPARAM(0));
    assert!(full().is_none());
    unsafe {
        assert!(!IsWindow(Some(h(win))).as_bool());
        assert!(GetWindowLongPtrW(b, GWL_STYLE) as u32 & WS_CHILD.0 == 0, "終了の前に最上位へ戻っていない");
        assert_eq!(GetWindow(b, GW_OWNER).ok(), Some(hz.main));
    }
    play(EditState::Edit);
    play(EditState::Preview);
    assert!(full().is_none(), "閉じる途中で全画面になった");
    play(EditState::Edit);
    let after = store::load(&store_file()).store.current;
    assert!(after.windows.is_empty() && after.main.titles() == keys);
    assert!(after.main.panes().iter().any(|p| p.play_fullscreen));
    pump_for(1400);
    assert!(hz.is_embedded(b));
    assert_ok("閉じるのを取り消した");

    // 配置の切り替え
    app::save_as("全画面").unwrap();
    play(EditState::Preview);
    assert!(full().is_some());
    app::switch_to(0);
    pump();
    assert!(full().is_none() && hz.is_embedded(b));
    assert_eq!(marked(), ["B,C"], "保存した配置の印が無い");
    unsafe {
        assert_eq!(GetParent(b).ok(), Some(hz.frame));
    }
    assert_ok("配置の切り替え");
    play(EditState::Edit);

    // 枠が隠れる
    play(EditState::Preview);
    assert!(full().is_some());
    unsafe {
        let _ = ShowWindow(hz.frame, SW_HIDE);
    }
    pump();
    assert!(full().is_none() && !hz.is_embedded(b));
    unsafe {
        assert!(IsWindow(Some(b)).as_bool());
        assert!(GetWindowLongPtrW(b, GWL_STYLE) as u32 & WS_CHILD.0 == 0);
        let _ = ShowWindow(hz.frame, SW_SHOWNA);
    }
    pump();
    assert!(hz.is_embedded(b));
    play(EditState::Edit);

    // タブを外す
    play(EditState::Preview);
    app::remove_key("B", None);
    pump();
    assert!(full().is_none());
    unsafe {
        assert!(IsWindow(Some(b)).as_bool() && GetWindowLongPtrW(b, GWL_STYLE) as u32 & WS_CHILD.0 == 0);
    }
    assert_ok("全画面の間にタブを外す");
    play(EditState::Edit);

    // 別窓の区画に印があれば、モニターは別窓の位置から取る
    let float = app::open_float(None, Node::default()).unwrap();
    app::move_tab("A", hz.root().pane_of("A").unwrap(), drag::Drop { frame: raw(float), target: Target::Root, dock: Dock::Center });
    pump();
    let pane = with_app(|x| x.frame(raw(float)).and_then(|f| f.root.pane_of("A"))).flatten().unwrap();
    app::toggle_play_fullscreen(raw(float), pane);
    assert_eq!(marked(), ["A"]);
    play(EditState::Preview);
    assert_eq!(full().map(|f| f.1), Some(raw(a)));
    assert_eq!(fullscreen::TEST_MONITOR_OF.with(|c| c.get()), raw(float), "モニターを別窓から取っていない");
    unsafe {
        assert_eq!(GetWindow(h(full().unwrap().0), GW_OWNER).ok(), Some(hz.main));
    }
    app::close_float(raw(float));
    pump();
    assert!(full().is_none());
    unsafe {
        assert!(IsWindow(Some(a)).as_bool() && GetWindowLongPtrW(a, GWL_STYLE) as u32 & WS_CHILD.0 == 0);
    }
    play(EditState::Edit);
    app::add_window(a, hz.frame, Target::Root, Dock::Left);
    pump();

    // 全部を戻す（プラグインの終了と同じ道）
    app::toggle_play_fullscreen(raw(hz.frame), hz.root().pane_of("A").unwrap());
    play(EditState::Preview);
    assert_eq!(full().map(|f| f.1), Some(raw(a)));
    app::release_all(false);
    pump();
    assert!(full().is_none());
    unsafe {
        assert!(IsWindow(Some(a)).as_bool() && GetWindowLongPtrW(a, GWL_STYLE) as u32 & WS_CHILD.0 == 0);
    }
    play(EditState::Edit);
    app::scan(false);
    pump();

    // 全画面の窓が壊されても、中の窓は残る
    play(EditState::Preview);
    let (win, _) = full().unwrap();
    unsafe {
        let _ = DestroyWindow(h(win));
    }
    pump();
    assert!(full().is_none());
    unsafe {
        assert!(IsWindow(Some(a)).as_bool(), "中の窓が一緒に壊れた");
        assert_eq!(GetParent(a).ok(), Some(hz.frame));
    }
    assert_ok("全画面の窓が壊された");
    play(EditState::Edit);

    // パネルが壊れる
    play(EditState::Preview);
    let (win, _) = full().unwrap();
    unsafe {
        let _ = DestroyWindow(a);
    }
    pump();
    assert!(full().is_none());
    unsafe {
        assert!(!IsWindow(Some(h(win))).as_bool(), "全画面の窓が残っている");
    }
    assert_ok("パネルが壊れた");
    play(EditState::Edit);
}

#[test]
fn win_harness_all() {
    s_embed_and_tabs();
    s_drag_dock_and_out();
    s_splitter_and_maximize();
    s_host_actions();
    s_close_cancel_and_restart();
    s_renamed_plugin_window();
    s_float_and_switch();
    s_previous_and_buttons();
    s_layout_history();
    s_history_dedupe_and_visible_gather();
    s_splitter_halve_and_escape();
    s_save_failure_and_overflow();
    s_pane_ops_and_saved();
    s_user_touched();
    s_play_fullscreen();
    s_load();
    let _ = std::fs::remove_dir_all(test_dir());
}
