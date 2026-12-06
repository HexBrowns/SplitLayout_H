//! 自作（HexBrowns 製）のプラグインの窓を 1 つの別窓にまとめる・タブを名前で前に出す（v0.4.0。ユーザーの指示、2026-10-24）。
//!
//! - 自作かは、窓を作った DLL が印の関数 `hexbrowns_plugin_v1` を書き出しているかで見る（共通の部品 `hexbrowns_mark.rs`。ファイル名では見ない）。
//!   中の窓（`register_window_client` した窓）のクラスを登録したモジュール（`GCLP_HMODULE`）を調べる。aviutl2-eframe の窓は winit がプラグインの DLL で登録する
//! - まとめる先は、自作の窓をいちばん多く持つ別窓（無ければ新しく開く）の、自作の窓のある区画（無ければいちばん上の区画）
//! - 他のプラグイン（EditHexus のパレット）からは、書き出した `hexbrowns_split_tabs_v1`（タブの名前の一覧）と `hexbrowns_split_front_v1`（名前で前に出す）で呼ぶ。
//!   一覧は窓を並べ直すたびに写しを更新し、前に出すのは主の枠へメッセージで送って UI スレッドで行う（どのスレッドから呼ばれてもよい）

use std::sync::atomic::Ordering;

use std::sync::Mutex;
use windows::core::s;
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::GetProcAddress;
use windows::Win32::UI::WindowsAndMessaging::{GetClassLongPtrW, GetWindow, PostMessageW, GCLP_HMODULE, GW_CHILD};

use crate::app::{self, with_app};
use crate::host::{self, h, raw};
use crate::model::{Dock, Target};

/// 他のプラグインに見せるタブの名前（並べ直すたびに写す）
static TABS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// 分離の窓の中の窓が、HexBrowns 製のプラグインの窓か
pub fn is_own_plugin_window(panel: HWND) -> bool {
    unsafe {
        let Ok(child) = GetWindow(panel, GW_CHILD) else { return false };
        if child.0.is_null() {
            return false;
        }
        let module = GetClassLongPtrW(child, GCLP_HMODULE);
        if module == 0 {
            return false;
        }
        GetProcAddress(HMODULE(module as _), s!("hexbrowns_plugin_v1")).is_some()
    }
}

/// 自作の窓を 1 つの別窓にまとめる（UI スレッドで。編集メニューから主の枠へ送ったメッセージで呼ぶ）
pub fn gather_own() {
    crate::fullscreen::leave("自作の窓をまとめる");
    let Some(main) = with_app(|a| a.main_window).filter(|m| *m != 0) else { return };
    // はめ込んでいる自作の窓（鍵と、いまの枠）
    let embedded: Vec<(String, isize, isize)> = with_app(|a| {
        a.embedded.values().filter(|e| is_own_plugin_window(h(e.hwnd))).map(|e| (e.key.clone(), e.hwnd, e.frame)).collect()
    })
    .unwrap_or_default();
    // まだはめ込んでいない分離の窓のうち、自作のもの
    let loose: Vec<HWND> = {
        let embedded_hwnds: Vec<isize> = with_app(|a| a.embedded.keys().copied().collect()).unwrap_or_default();
        host::enum_panel_windows(h(main)).into_iter().filter(|w| !embedded_hwnds.contains(&raw(*w)) && is_own_plugin_window(*w)).collect()
    };
    if embedded.is_empty() && loose.is_empty() {
        tracing::info!("まとめる自作のプラグインの窓が無かった（本体の区画に収まっている窓は、先に「ウィンドウを分離」してから）");
        return;
    }
    // まとめる先: 自作の窓をいちばん多く持つ別窓。無ければ新しく開く
    let float = with_app(|a| {
        a.frames
            .iter()
            .filter(|f| f.kind == crate::frame::FrameKind::Float)
            .map(|f| (embedded.iter().filter(|(_, _, fr)| *fr == f.hwnd).count(), f.hwnd))
            .max_by_key(|(n, _)| *n)
            .map(|(_, hwnd)| hwnd)
    })
    .flatten();
    let float = match float {
        Some(f) => f,
        None => match app::open_float(None, crate::model::Node::default()) {
            Some(f) => raw(f),
            None => {
                tracing::warn!("自作の窓をまとめる別窓を開けなかった");
                return;
            }
        },
    };
    let mut moved = 0;
    for (key, hwnd, frame) in &embedded {
        if *frame == float {
            continue;
        }
        let ok = with_app(|a| {
            // 先に入れた自作の窓の区画（無ければ別窓のいちばん上）へ、タブとして入れる
            let target = a
                .frame(float)
                .and_then(|f| embedded.iter().filter(|(k, _, _)| k != key).find_map(|(k, _, _)| f.root.pane_of(k)))
                .map(Target::Pane)
                .unwrap_or(Target::Root);
            a.remove_key_everywhere(key);
            let f = a.frame_mut(float)?;
            if !f.root.insert(target, key, Dock::Center) {
                f.root.insert(Target::Root, key, Dock::Center);
            }
            f.maximized = None;
            Some(())
        })
        .flatten();
        if ok.is_some() {
            if let Some(mut e) = with_app(|a| a.embedded.remove(hwnd)).flatten() {
                host::move_to_frame(&mut e, h(float));
                with_app(|a| a.embedded.insert(*hwnd, e));
            }
            moved += 1;
        }
    }
    for w in &loose {
        let target = with_app(|a| {
            a.frame(float).and_then(|f| embedded.iter().find_map(|(k, _, _)| f.root.pane_of(k))).map(Target::Pane).unwrap_or(Target::Root)
        })
        .unwrap_or(Target::Root);
        app::add_window(*w, h(float), target, Dock::Center);
        moved += 1;
    }
    with_app(|a| a.save());
    app::relayout_all();
    tracing::info!("自作のプラグインの窓 {moved} 枚を 1 つの別窓にまとめた（もともとそこにあった {} 枚を含めず）", embedded.iter().filter(|(_, _, f)| *f == float).count());
}

/// タブの名前の写しを更新する（並べ直すたびに呼ぶ）
pub fn publish_tabs() {
    let keys = with_app(|a| a.all_keys()).unwrap_or_default();
    if let Ok(mut t) = TABS.lock() {
        *t = keys;
    }
}

/// 名前でタブを前に出す（UI スレッドで）。別窓なら窓も前に出す
pub fn front_key(key: &str) -> bool {
    let done = with_app(|a| {
        let frame = a.frame_of_key(key)?;
        let f = a.frame_mut(frame)?;
        let pane = f.root.pane_of(key)?;
        f.root.activate_title(key);
        if f.maximized.is_some_and(|m| m != pane) {
            f.maximized = None;
        }
        let float = f.kind == crate::frame::FrameKind::Float;
        let panel = a.embedded.values().find(|e| e.key == key).map(|e| e.hwnd);
        Some((frame, float, panel))
    })
    .flatten();
    let Some((frame, float, panel)) = done else { return false };
    app::relayout(h(frame));
    if float {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(h(frame));
        }
    }
    if let Some(p) = panel {
        host::activate_panel(h(p));
    }
    app::save();
    tracing::info!("「{key}」のタブを前に出した（ほかのプラグインから）");
    true
}

/// タブの名前の一覧を UTF-8 の改行区切りで buf に書く。要る大きさを返す（cap が足りなければ書かない）
#[no_mangle]
pub extern "C" fn hexbrowns_split_tabs_v1(buf: *mut u8, cap: usize) -> usize {
    std::panic::catch_unwind(|| {
        let text = TABS.lock().map(|t| t.join("\n")).unwrap_or_default();
        let bytes = text.as_bytes();
        if !buf.is_null() && cap >= bytes.len() {
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf, bytes.len()) };
        }
        bytes.len()
    })
    .unwrap_or(0)
}

/// 名前（UTF-8）のタブを前に出すよう頼む。頼めたら 1（実際に前に出たかはログに出る）
#[no_mangle]
pub extern "C" fn hexbrowns_split_front_v1(name: *const u8, len: usize) -> i32 {
    std::panic::catch_unwind(|| {
        if name.is_null() {
            return 0;
        }
        let key = String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(name, len) }).into_owned();
        let frame = crate::app::MAIN_FRAME.load(Ordering::Acquire);
        if frame == 0 {
            return 0;
        }
        let p = Box::into_raw(Box::new(key));
        match unsafe { PostMessageW(Some(h(frame)), app::WM_APP_FRONT_KEY, WPARAM(0), LPARAM(p as isize)) } {
            Ok(()) => 1,
            Err(_) => {
                drop(unsafe { Box::from_raw(p) });
                0
            }
        }
    })
    .unwrap_or(0)
}

/// 主の枠のメッセージで、頼まれた名前を受け取って前に出す
pub fn handle_front_key(lp: LPARAM) {
    if lp.0 == 0 {
        return;
    }
    let key = unsafe { Box::from_raw(lp.0 as *mut String) };
    if !front_key(&key) {
        tracing::info!("「{key}」のタブが配置に無いので前に出せなかった");
    }
}
