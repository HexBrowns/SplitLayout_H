//! 色とフォントの表（このプラグインの色はここだけに置く。値は COLORREF の 0x00BBGGRR）
//!
//! 本体の配色（`style.conf` の `[Color]`）とフォント（`[Font]` の `Control`）を、登録のときに 1 回読む（`load_from_host`）。
//! 取れないキーは `Theme::DEFAULT` の値を使う。取った色でも、タブの文字の読みやすさを `corrected` で保つ:
//! 窓の無いタブ（灰色）の文字は見出しと前のタブの背景に対して明暗の比 4.5 以上、裏のタブの文字は灰色より高い比にする。

use std::cell::{Cell, RefCell};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    /// 区画の間の隙間（区切り）
    pub gap: u32,
    /// マウスを載せた区切り
    pub gap_hover: u32,
    /// 見出し
    pub header: u32,
    /// 前のタブの背景
    pub tab_active: u32,
    /// 強調（前のタブの上の線・最大化中のボタン）
    pub accent: u32,
    /// はめ込みの無い区画の背景
    pub body: u32,
    /// 前のタブの文字・ボタンの印
    pub text: u32,
    /// 裏のタブの文字・区画の案内文
    pub text_back: u32,
    /// 窓の無いタブの文字
    pub text_gone: u32,
    /// 保存できないことを知らせる帯
    pub banner: u32,
    pub banner_text: u32,
}

/// タブの文字の、明暗の比の下限（小さい文字の目安）
pub const MIN_CONTRAST: f64 = 4.5;
/// 見出しと文字の端の色（白か黒）との比の下限（灰色・裏・前の 3 段の濃さを分ける余地）
const BG_ROOM: f64 = 7.0;
const TAB_BG_ROOM: f64 = 6.0;

const WHITE: u32 = 0x00FF_FFFF;
const BLACK: u32 = 0x0000_0000;

impl Theme {
    pub const DEFAULT: Theme = Theme {
        gap: 0x0014_1414,
        gap_hover: 0x00E6_8E3A,
        header: 0x0026_2626,
        tab_active: 0x003A_3A3A,
        accent: 0x00E6_8E3A,
        body: 0x001E_1E1E,
        text: 0x00E6_E6E6,
        text_back: 0x00CC_CCCC,
        text_gone: 0x00A6_A6A6,
        banner: 0x0020_2080,
        banner_text: 0x00FF_FFFF,
    };

    /// 本体の色の表（キー → RGB）から作る
    pub fn from_host(get: impl Fn(&str) -> Option<(u8, u8, u8)>) -> Theme {
        let d = Theme::DEFAULT;
        let c = |key: &str, def: u32| get(key).map(|(r, g, b)| rgb(r, g, b)).unwrap_or(def);
        Theme {
            gap: c("WindowSeparator", d.gap),
            gap_hover: c("BorderFocus", d.gap_hover),
            header: c("Background", d.header),
            tab_active: c("TitleHeader", d.tab_active),
            accent: c("BorderFocus", d.accent),
            body: c("Background", d.body),
            text: c("Text", d.text),
            text_back: d.text_back,
            text_gone: c("TextDisable", d.text_gone),
            banner: d.banner,
            banner_text: d.banner_text,
        }
        .corrected()
    }

    /// 読みやすさの下限を満たすように直した色
    pub fn corrected(mut self) -> Theme {
        // 見出しに対して比が大きい方の端（暗い見出しなら白、明るい見出しなら黒）
        let ink = if contrast(WHITE, self.header) >= contrast(BLACK, self.header) { WHITE } else { BLACK };
        let paper = if ink == WHITE { BLACK } else { WHITE };
        // 中間の明るさの背景は、文字の端の色から離す
        self.header = toward(self.header, paper, |c| contrast(ink, c) >= BG_ROOM);
        self.body = toward(self.body, paper, |c| contrast(ink, c) >= BG_ROOM);
        let header = self.header;
        self.tab_active = toward(self.tab_active, header, |c| contrast(ink, c) >= TAB_BG_ROOM);
        let tab = self.tab_active;
        let readable = |c: u32| contrast(c, header) >= MIN_CONTRAST && contrast(c, tab) >= MIN_CONTRAST;
        // 灰色が裏のタブより目立たないように、端の色に寄りすぎていたら戻す
        let ceiling = contrast(ink, header) * 0.75;
        let mut gone = toward(self.text_gone, ink, readable);
        let mut step = 1;
        while contrast(gone, header) > ceiling && step <= STEPS {
            let next = mix(gone, header, step as f64 / STEPS as f64);
            if !readable(next) {
                break;
            }
            gone = next;
            step += 1;
        }
        self.text_gone = gone;
        self.text_back = mix(gone, ink, 0.45);
        if contrast(self.text, header) < contrast(self.text_back, header) || contrast(self.text, tab) < MIN_CONTRAST {
            self.text = ink;
        }
        self
    }
}

const STEPS: u32 = 50;

/// `from` を `to` へ少しずつ寄せて、最初に ok になった色（ならなければ `to`）
fn toward(from: u32, to: u32, ok: impl Fn(u32) -> bool) -> u32 {
    (0..=STEPS).map(|i| mix(from, to, i as f64 / STEPS as f64)).find(|c| ok(*c)).unwrap_or(to)
}

fn mix(a: u32, b: u32, t: f64) -> u32 {
    let ch = |shift: u32| {
        let (x, y) = (((a >> shift) & 0xFF) as f64, ((b >> shift) & 0xFF) as f64);
        ((x + (y - x) * t).round() as u32).min(255) << shift
    };
    ch(0) | ch(8) | ch(16)
}

pub fn rgb(r: u8, g: u8, b: u8) -> u32 {
    r as u32 | ((g as u32) << 8) | ((b as u32) << 16)
}

/// 相対輝度（WCAG）
fn luminance(c: u32) -> f64 {
    let ch = |shift: u32| {
        let v = ((c >> shift) & 0xFF) as f64 / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * ch(0) + 0.7152 * ch(8) + 0.0722 * ch(16)
}

/// 明暗の比（1〜21）
pub fn contrast(a: u32, b: u32) -> f64 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

// ---- フォント ----

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontChoice {
    pub name: String,
    /// 96dpi での文字の高さ（画素）
    pub size: i32,
}

pub const DEFAULT_FONT: &str = "Yu Gothic UI";
const DEFAULT_SIZE: i32 = 12;
/// 見出しの高さ（24）に収まる範囲
const SIZE_RANGE: (i32, i32) = (9, 18);

/// 本体のフォントの名前と大きさから選ぶ（取れない値は今の値）
pub fn choose_font(name: &str, size: f32) -> FontChoice {
    let name = if name.trim().is_empty() { DEFAULT_FONT.to_string() } else { name.trim().to_string() };
    let size = if size.is_finite() && size > 0.0 { (size.round() as i32).clamp(SIZE_RANGE.0, SIZE_RANGE.1) } else { DEFAULT_SIZE };
    FontChoice { name, size }
}

thread_local! {
    static THEME: Cell<Theme> = const { Cell::new(Theme::DEFAULT) };
    static FONT: RefCell<Option<FontChoice>> = const { RefCell::new(None) };
}

pub fn theme() -> Theme {
    THEME.with(|t| t.get())
}

pub fn font_choice() -> FontChoice {
    FONT.with(|f| f.borrow().clone()).unwrap_or_else(|| choose_font("", 0.0))
}

/// `from_host` が読む本体の色のキー（`style.conf` の `[Color]`）
const HOST_KEYS: [&str; 6] = ["Background", "WindowSeparator", "TitleHeader", "BorderFocus", "Text", "TextDisable"];

/// 本体の配色とフォントを読む（`register` から、本体の設定が読める状態で呼ぶ。UI スレッド）
pub fn load_from_host() {
    let values = HOST_KEYS.map(|key| (key, aviutl2::config::get_color_code(key).ok().flatten()));
    let theme = Theme::from_host(|key| values.iter().find(|v| v.0 == key).and_then(|v| v.1));
    THEME.with(|t| t.set(theme));
    if let Ok(info) = aviutl2::config::get_font_info("Control") {
        let choice = choose_font(&info.name, info.size);
        FONT.with(|f| *f.borrow_mut() = Some(choice));
    }
}

// ---- ドラッグの重ね窓（乗算済みの ARGB） ----

const fn argb(a: u32, r: u32, g: u32, b: u32) -> u32 {
    (a << 24) | ((r * a / 255) << 16) | ((g * a / 255) << 8) | (b * a / 255)
}

pub const PREVIEW: u32 = argb(0x60, 0x3a, 0x8e, 0xe6);
pub const PREVIEW_EDGE: u32 = argb(0xE0, 0x3a, 0x8e, 0xe6);
pub const GUIDE: u32 = argb(0xE8, 0x2c, 0x2c, 0x2c);
pub const GUIDE_EDGE: u32 = argb(0xFF, 0x80, 0x80, 0x80);
pub const GUIDE_MARK: u32 = argb(0xFF, 0x3a, 0x8e, 0xe6);
pub const GUIDE_HOT: u32 = argb(0xF0, 0x3a, 0x8e, 0xe6);
pub const GUIDE_HOT_MARK: u32 = argb(0xFF, 0xF0, 0xF0, 0xF0);

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_readable(name: &str, t: Theme) {
        for bg in [t.header, t.tab_active] {
            assert!(contrast(t.text_gone, bg) >= MIN_CONTRAST, "{name}: 灰色の文字の比 {:.2}（{t:08X?}）", contrast(t.text_gone, bg));
            assert!(contrast(t.text, bg) >= MIN_CONTRAST, "{name}: 前のタブの文字の比 {:.2}", contrast(t.text, bg));
        }
        assert!(contrast(t.text_back, t.header) > contrast(t.text_gone, t.header), "{name}: 裏のタブが灰色より目立たない {t:08X?}");
        assert!(contrast(t.text, t.header) >= contrast(t.text_back, t.header), "{name}: 前のタブが裏より目立たない {t:08X?}");
        assert!(contrast(t.text_back, t.body) >= MIN_CONTRAST, "{name}: 案内文が読めない");
    }

    #[test]
    fn contrast_of_black_and_white() {
        assert!((contrast(WHITE, BLACK) - 21.0).abs() < 0.01);
        assert!((contrast(WHITE, WHITE) - 1.0).abs() < 0.01);
        // 直す前の灰色（0x707070 と見出し 0x262626）は下限に届かない
        assert!(contrast(0x0070_7070, 0x0026_2626) < MIN_CONTRAST);
    }

    #[test]
    fn default_and_host_themes_are_readable() {
        assert_readable("既定", Theme::DEFAULT);
        assert_readable("既定を直した", Theme::DEFAULT.corrected());
        assert_eq!(Theme::from_host(|_| None), Theme::DEFAULT.corrected(), "取れなければ今の値");
        // 本体の style.conf の値
        let conf = |k: &str| match k {
            "Background" => Some((0x20, 0x20, 0x20)),
            "WindowSeparator" => Some((0, 0, 0)),
            "TitleHeader" => Some((0x40, 0x40, 0x40)),
            "BorderFocus" => Some((0x80, 0x80, 0xe0)),
            "Text" => Some((0xff, 0xff, 0xff)),
            "TextDisable" => Some((0x90, 0x90, 0x90)),
            _ => None,
        };
        let t = Theme::from_host(conf);
        assert_eq!((t.header, t.gap, t.text), (rgb(0x20, 0x20, 0x20), 0, WHITE));
        assert_readable("style.conf", t);
        // 明るい配色・中間の明るさ・1 色だけ・文字の色が背景と同じ
        for (name, bg, title, text, dim) in [
            ("明るい", 0xf0u8, 0xd8u8, 0x10u8, 0xa0u8),
            ("中間", 0x80, 0x90, 0xff, 0x90),
            ("1 色", 0x40, 0x40, 0x40, 0x40),
            ("白だけ", 0xff, 0xff, 0xff, 0xff),
            ("黒だけ", 0x00, 0x00, 0x00, 0x00),
            ("無効の文字が白", 0x20, 0x40, 0x80, 0xff),
        ] {
            let t = Theme::from_host(|k| {
                let v = match k {
                    "Background" => bg,
                    "TitleHeader" => title,
                    "Text" => text,
                    "TextDisable" => dim,
                    _ => return None,
                };
                Some((v, v, v))
            });
            assert_readable(name, t);
        }
    }

    #[test]
    fn font_falls_back_and_clamps() {
        assert_eq!(choose_font("", 0.0), FontChoice { name: DEFAULT_FONT.into(), size: 12 });
        assert_eq!(choose_font("Meiryo", 13.0), FontChoice { name: "Meiryo".into(), size: 13 });
        assert_eq!(choose_font("Meiryo", 40.0).size, 18);
        assert_eq!(choose_font("Meiryo", f32::NAN).size, 12);
    }
}
