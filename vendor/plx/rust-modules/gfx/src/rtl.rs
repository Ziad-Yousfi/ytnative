//! **Arabic and Hebrew for the UI's text renderer**: the half of it SDL2_ttf 2.0.x cannot do.
//!
//! Every television draws the application's text with its own SDL2_ttf 2.0.10 or 2.0.14: one face
//! per call, a left-to-right advance loop keyed on codepoints, and no shaper. That is enough for
//! Latin, Cyrillic, Greek, CJK and the emoji face, and it is structurally wrong for two scripts a
//! Plex library routinely carries. Arabic letters change shape with their neighbours (contextual
//! joining, the lam-alef ligature, marks placed by the font's anchors), and Arabic and Hebrew both
//! run right to left inside lines that may also hold Latin words and numbers (the Unicode
//! Bidirectional Algorithm, UAX #9). Drawing either through SDL2_ttf with a face that merely HAS
//! the glyphs prints fluent-looking wrong text (letters unjoined, words backwards), which is
//! worse than the boxes it replaces, and is why the chain carried no such face until this module.
//!
//! **The engine is the one the subtitles already use.** `libass-plx` (`ci/build-libass.py`) links a
//! pinned FreeType, HarfBuzz and FriBidi statically and exports only its `plx_ass_*` facade; ABI 4
//! added `plx_ass_text_*` (`src/ass_text.c`), and this module binds that surface (the facade is at
//! ABI 5 now; its changes, `plx_ass_add_font`, `PlxAssStats` and the premultiplied output of
//! `plx_ass_render`, are all outside the `plx_ass_text_*` calls bound here):
//!
//! * [`bidi`]: FriBidi's resolved levels (after rule L1), the visual order (rule L2) and the
//!   mirrored brackets of one line. `text.rs` groups the line into runs from these.
//! * [`Face`]: one bundled face at one pixel size. A run is shaped by HarfBuzz from its LOGICAL
//!   text plus a direction, rasterized by FreeType, and returned as an 8-bit coverage box with its
//!   own baseline; `text.rs` composites it beside the SDL2_ttf runs on the shared baseline.
//!
//! Runs of every other script stay on SDL2_ttf, byte for byte: a Latin, Cyrillic or CJK library
//! never loads this library for its labels, and a label's Latin words beside an Arabic one are
//! still Inter drawn by the television's own renderer.
//!
//! **Failure is the old picture, never a wrong one.** If the library is missing, refuses its ABI or
//! a face will not open, [`available`] is false and `text.rs` treats the Arabic and Hebrew links as
//! empty: those characters fall through to the base face's boxes, exactly as before this module.
//!
//! Main thread only, like every SDL2_ttf call in `text.rs`: the facade's FreeType library and
//! HarfBuzz faces are this module's own, separate from libass's on the subtitle worker.

use std::ffi::CString;
use std::os::raw::{c_char, c_int, c_void};
use std::sync::OnceLock;

/// `PlxTextRun` in `include/ass.h`.
#[repr(C)]
struct NativeRun {
    width: c_int,
    ascent: c_int,
    height: c_int,
    alpha: *const u8,
}

/// The facade ABI this file is written against (`PLX_ASS_ABI_VERSION`); any other is not used.
const NATIVE_ABI: u32 = 5;
/// `plx_ass_text_bidi`'s own bound, mirrored so an over-long line is refused here without a call.
const BIDI_MAX_CHARS: usize = 16_384;

plx_base::dynlib! {
    native_text: ["libass-plx-host.so.0", "libass-plx.so.0", "libass-plx.0.dylib"] {
        fn plx_ass_abi_version() -> u32;
        fn plx_ass_text_open(path: *const c_char, px: c_int) -> *mut c_void;
        fn plx_ass_text_close(text: *mut c_void);
        fn plx_ass_text_measure(text: *mut c_void, utf8: *const c_char, len: usize, rtl: c_int,
                                out: *mut NativeRun) -> c_int;
        fn plx_ass_text_render(text: *mut c_void, utf8: *const c_char, len: usize, rtl: c_int,
                               out: *mut NativeRun) -> c_int;
        fn plx_ass_text_bidi(chars: *const u32, n: c_int, levels: *mut u8, visual: *mut i32,
                             mirrored: *mut u32) -> c_int;
    }
}

/// Where the bundled library and faces live: beside the binary on the television and in the
/// simulators, `pkg/` for the host unit tests (the same split `plx_media`'s ASS renderer makes).
pub(crate) fn asset_dir() -> std::path::PathBuf {
    #[cfg(any(test, feature = "test-support"))]
    {
        std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../pkg"))
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        plx_base::paths::app_dir().to_path_buf()
    }
}

/// Which shaping backend is active: `Native` (`libass-plx`), `WinTtf` (`SDL2_ttf.dll` 2.20+ with
/// HarfBuzz on Windows, plus pure-Rust UAX #9 bidi), or `None`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Backend {
    None,
    Native,
    #[cfg(windows)]
    WinTtf,
}

fn backend() -> Backend {
    static BACKEND: OnceLock<Backend> = OnceLock::new();
    *BACKEND.get_or_init(|| {
        if native_text::load(Some(&asset_dir())).ok()
            && unsafe { plx_ass_abi_version() } == NATIVE_ABI
        {
            plx_base::eventlog::log("rtl: shaping library loaded");
            return Backend::Native;
        }
        #[cfg(windows)]
        if win_ttf::available() {
            plx_base::eventlog::log("rtl: using SDL2_ttf HarfBuzz + fallback bidi (Windows)");
            return Backend::WinTtf;
        }
        plx_base::eventlog::log("rtl: shaping library unavailable");
        Backend::None
    })
}

/// Is a shaping backend available? Initializes it on the first ask, once.
pub(crate) fn available() -> bool {
    backend() != Backend::None
}

/// Can `cp` make any part of a line right-to-left? The cheap gate in front of [`bidi`]: true for
/// the strong right-to-left and Arabic-number ranges (Hebrew, Arabic, Syriac, Thaana, NKo and
/// their supplements and presentation forms) and the explicit right-to-left controls. A line
/// without one is entirely left to right by rules P2/P3 and W1-W7, so it never needs FriBidi.
pub(crate) fn may_be_rtl(cp: u32) -> bool {
    matches!(cp,
        0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF | 0x10800..=0x10FFF | 0x1E800..=0x1EFFF
        // RLM, RLE, RLO, RLI (ALM, U+061C, is inside the Arabic block)
        | 0x200F | 0x202B | 0x202E | 0x2067)
}

/// A line's bidirectional analysis, indexed by CHARACTER (not byte).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Bidi {
    /// Resolved embedding level per character, after rule L1. Odd is right to left.
    pub levels: Vec<u8>,
    /// `visual[i]` is the character drawn at visual position `i`, counted from the left.
    pub visual: Vec<usize>,
    /// The character to draw for each logical one: its mirrored bracket where its level is odd.
    pub mirrored: Vec<char>,
}

/// Bidirectionally analyse one line. `None` when the line needs no reordering at all (no character
/// can be right to left, see [`may_be_rtl`]), when no backend is available, or when it refuses.
pub(crate) fn bidi(s: &str) -> Option<Bidi> {
    if !s.chars().any(|c| may_be_rtl(c as u32)) {
        return None;
    }
    match backend() {
        Backend::None => None,
        #[cfg(windows)]
        Backend::WinTtf => fallback_bidi::bidi(s),
        Backend::Native => {
            let chars: Vec<u32> = s.chars().map(|c| c as u32).collect();
            if chars.len() > BIDI_MAX_CHARS {
                return None;
            }
            let n = chars.len();
            let (mut levels, mut visual, mut mirrored) = (vec![0u8; n], vec![0i32; n], vec![0u32; n]);
            let r = unsafe {
                plx_ass_text_bidi(chars.as_ptr(), n as c_int, levels.as_mut_ptr(), visual.as_mut_ptr(),
                                  mirrored.as_mut_ptr())
            };
            if r < 0 {
                return None;
            }
            let visual: Vec<usize> = visual.into_iter().map(|v| v as usize).collect();
            // A permutation of 0..n, or the reply is not one this module can use.
            let mut seen = vec![false; n];
            for &v in &visual {
                if v >= n || std::mem::replace(&mut seen[v], true) {
                    return None;
                }
            }
            let mirrored = mirrored
                .iter()
                .zip(s.chars())
                .map(|(&m, c)| char::from_u32(m).unwrap_or(c))
                .collect();
            Some(Bidi { levels, visual, mirrored })
        }
    }
}

/// One shaped run's box: `alpha` is `w * h` coverage bytes (empty from [`Face::measure`]), the
/// baseline `ascent` rows below its top.
pub(crate) struct Shaped {
    pub w: i32,
    pub h: i32,
    pub ascent: i32,
    pub alpha: Vec<u8>,
}

/// One bundled face at one pixel size, opened by the shaping library.
pub(crate) struct Face(*mut c_void);

impl Face {
    /// `None` if no shaping backend is available or the file will not open at `px`.
    pub(crate) fn open(path: &std::path::Path, px: i32) -> Option<Face> {
        match backend() {
            Backend::None => None,
            #[cfg(windows)]
            Backend::WinTtf => win_ttf::open(path, px).map(Face),
            Backend::Native => {
                let c = CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
                let p = unsafe { plx_ass_text_open(c.as_ptr(), px) };
                (!p.is_null()).then_some(Face(p))
            }
        }
    }

    fn call(&self, s: &str, rtl: bool, render: bool) -> Option<Shaped> {
        match backend() {
            Backend::None => None,
            #[cfg(windows)]
            Backend::WinTtf => win_ttf::call(self.0, s, rtl, render),
            Backend::Native => {
                let mut out = NativeRun { width: 0, ascent: 0, height: 0, alpha: std::ptr::null() };
                let f = if render { plx_ass_text_render } else { plx_ass_text_measure };
                let r = unsafe { f(self.0, s.as_ptr().cast(), s.len(), rtl as c_int, &mut out) };
                if r != 0 || out.width < 0 || out.height < 0 {
                    return None;
                }
                let alpha = if render && out.width > 0 && out.height > 0 && !out.alpha.is_null() {
                    unsafe { std::slice::from_raw_parts(out.alpha, (out.width * out.height) as usize) }.to_vec()
                } else {
                    Vec::new()
                };
                Some(Shaped { w: out.width, h: out.height, ascent: out.ascent, alpha })
            }
        }
    }

    /// The box `s` (one directional run, logical order) would render into. It runs the same layout
    /// pass as [`Self::render`], rasterizing every glyph, because the box is the ink's extent; it
    /// stops before compositing the coverage buffer, so it returns no alpha.
    pub(crate) fn measure(&self, s: &str, rtl: bool) -> Option<Shaped> {
        self.call(s, rtl, false)
    }

    /// Shape and rasterize `s` (one directional run, logical order).
    pub(crate) fn render(&self, s: &str, rtl: bool) -> Option<Shaped> {
        self.call(s, rtl, true)
    }

    /// Hand the handle to a process-lifetime cache slot (`text.rs` keeps one per face and size,
    /// as it does every SDL2_ttf face).
    pub(crate) fn into_raw(self) -> *mut c_void {
        let p = self.0;
        std::mem::forget(self);
        p
    }

    /// Use a cached handle without taking it back.
    ///
    /// # Safety
    /// `p` must come from [`Face::into_raw`]; cached handles are never closed.
    pub(crate) unsafe fn borrow_raw(p: *mut c_void) -> std::mem::ManuallyDrop<Face> {
        std::mem::ManuallyDrop::new(Face(p))
    }
}

impl Drop for Face {
    fn drop(&mut self) {
        match backend() {
            Backend::None => {}
            #[cfg(windows)]
            Backend::WinTtf => win_ttf::close(self.0),
            Backend::Native => unsafe { plx_ass_text_close(self.0) },
        }
    }
}

#[cfg(windows)]
mod win_ttf {
    use super::Shaped;
    use plx_base::dynlib::Handle;
    use std::ffi::CString;
    use std::os::raw::{c_char, c_int, c_void};
    use std::sync::OnceLock;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SdlColor {
        r: u8,
        g: u8,
        b: u8,
        a: u8,
    }

    #[repr(C)]
    struct SdlSurface {
        flags: u32,
        format: *mut c_void,
        w: c_int,
        h: c_int,
        pitch: c_int,
        pixels: *mut c_void,
    }

    struct Api {
        open_font: unsafe extern "C" fn(*const c_char, c_int) -> *mut c_void,
        close_font: unsafe extern "C" fn(*mut c_void),
        set_hinting: unsafe extern "C" fn(*mut c_void, c_int),
        set_direction: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
        font_ascent: unsafe extern "C" fn(*const c_void) -> c_int,
        size_utf8: unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_int, *mut c_int) -> c_int,
        render_blended: unsafe extern "C" fn(*mut c_void, *const c_char, SdlColor) -> *mut SdlSurface,
        free_surface: unsafe extern "C" fn(*mut SdlSurface),
    }

    fn api() -> Option<&'static Api> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        API.get_or_init(|| {
            let ttf = Handle::open_loaded(&["SDL2_ttf.dll"])
                .or_else(|| Handle::open(&["SDL2_ttf.dll"]))?.0;
            let sdl = Handle::open_loaded(&["SDL2.dll"])
                .or_else(|| Handle::open(&["SDL2.dll"]))?.0;
            unsafe {
                Some(Api {
                    open_font: std::mem::transmute(ttf.sym("TTF_OpenFont")?),
                    close_font: std::mem::transmute(ttf.sym("TTF_CloseFont")?),
                    set_hinting: std::mem::transmute(ttf.sym("TTF_SetFontHinting")?),
                    set_direction: std::mem::transmute(ttf.sym("TTF_SetFontDirection")?),
                    font_ascent: std::mem::transmute(ttf.sym("TTF_FontAscent")?),
                    size_utf8: std::mem::transmute(ttf.sym("TTF_SizeUTF8")?),
                    render_blended: std::mem::transmute(ttf.sym("TTF_RenderUTF8_Blended")?),
                    free_surface: std::mem::transmute(sdl.sym("SDL_FreeSurface")?),
                })
            }
        })
        .as_ref()
    }

    pub(super) fn available() -> bool {
        api().is_some()
    }

    pub(super) fn open(path: &std::path::Path, px: i32) -> Option<*mut c_void> {
        if !(1..=512).contains(&px) {
            return None;
        }
        let a = api()?;
        let c = CString::new(path.to_str()?).ok()?;
        let font = unsafe { (a.open_font)(c.as_ptr(), px) };
        if font.is_null() {
            return None;
        }
        unsafe { (a.set_hinting)(font, 1) }; // TTF_HINTING_LIGHT
        Some(font)
    }

    pub(super) fn call(font: *mut c_void, s: &str, rtl: bool, render: bool) -> Option<Shaped> {
        if font.is_null() || s.len() > 4096 {
            return None;
        }
        if s.is_empty() {
            return Some(Shaped { w: 0, h: 0, ascent: 0, alpha: Vec::new() });
        }
        let a = api()?;
        let c = CString::new(s).ok()?;
        unsafe { (a.set_direction)(font, i32::from(rtl)) };
        let ascent = unsafe { (a.font_ascent)(font) };
        if !render {
            let (mut w, mut h) = (0, 0);
            if unsafe { (a.size_utf8)(font, c.as_ptr(), &mut w, &mut h) } != 0 {
                return None;
            }
            return Some(Shaped { w: w.max(0), h: h.max(0), ascent, alpha: Vec::new() });
        }
        let white = SdlColor { r: 255, g: 255, b: 255, a: 255 };
        let surf = unsafe { (a.render_blended)(font, c.as_ptr(), white) };
        if surf.is_null() {
            return None;
        }
        let (w, h, pitch, pixels) = unsafe {
            ((*surf).w, (*surf).h, (*surf).pitch as usize, (*surf).pixels as *const u8)
        };
        let mut alpha = Vec::new();
        if w > 0 && h > 0 && !pixels.is_null() {
            alpha.resize((w * h) as usize, 0);
            for y in 0..h as usize {
                let row = unsafe { std::slice::from_raw_parts(pixels.add(y * pitch), w as usize * 4) };
                let dst = &mut alpha[y * w as usize..(y + 1) * w as usize];
                for (x, d) in dst.iter_mut().enumerate() {
                    *d = row[x * 4 + 3];
                }
            }
        }
        unsafe { (a.free_surface)(surf) };
        Some(Shaped { w: w.max(0), h: h.max(0), ascent, alpha })
    }

    pub(super) fn close(font: *mut c_void) {
        if !font.is_null() {
            if let Some(a) = api() {
                unsafe { (a.close_font)(font) };
            }
        }
    }
}

#[cfg(any(windows, test))]
mod fallback_bidi {
    use super::{Bidi, BIDI_MAX_CHARS};

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Class {
        L, R, AL, EN, ES, ET, AN, CS, NSM, BN, B, S, WS, ON,
        LRE, RLE, LRO, RLO, PDF, LRI, RLI, FSI, PDI,
    }

    fn classify(c: char) -> Class {
        let cp = c as u32;
        match cp {
            0x200E => Class::L,
            0x200F => Class::R,
            0x061C => Class::AL,
            0x202A => Class::LRE,
            0x202B => Class::RLE,
            0x202C => Class::PDF,
            0x202D => Class::LRO,
            0x202E => Class::RLO,
            0x2066 => Class::LRI,
            0x2067 => Class::RLI,
            0x2068 => Class::FSI,
            0x2069 => Class::PDI,
            0x200B..=0x200D | 0xFEFF => Class::BN,
            0x000A | 0x000D | 0x001C..=0x001E | 0x0085 | 0x2029 => Class::B,
            0x0009 | 0x000B | 0x001F => Class::S,
            0x0020 | 0x000C | 0x1680 | 0x2000..=0x200A | 0x2028 | 0x205F | 0x3000 => Class::WS,
            0x0030..=0x0039 | 0x06F0..=0x06F9 => Class::EN,
            0x0660..=0x0669 | 0x066B..=0x066C => Class::AN,
            0x002B | 0x002D | 0x2212 => Class::ES,
            0x0023..=0x0025 | 0x00A2..=0x00A5 | 0x00B0 | 0x00B1 | 0x0609..=0x060A
            | 0x066A | 0x2030..=0x2034 | 0x20A0..=0x20CF => Class::ET,
            0x002C | 0x002E | 0x002F | 0x003A | 0x00A0 | 0x060C => Class::CS,
            // Combining marks (Latin, Hebrew niqqud, Arabic harakat, variation selectors)
            0x0300..=0x036F | 0x0591..=0x05BD | 0x05BF | 0x05C1..=0x05C2 | 0x05C4..=0x05C5
            | 0x05C7 | 0x0610..=0x061A | 0x064B..=0x065F | 0x0670 | 0x06D6..=0x06DC
            | 0x06DF..=0x06E4 | 0x06E7..=0x06E8 | 0x06EA..=0x06ED | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE00..=0xFE0F | 0xFE20..=0xFE2F => Class::NSM,
            // Arabic punctuation that is ON
            0x0600..=0x0608 | 0x060B | 0x060D..=0x060F | 0x061B | 0x061E..=0x061F
            | 0x066D | 0x06DD | 0x06DE | 0x06E9 => Class::ON,
            // Arabic letters & supplements & presentation forms
            0x0620..=0x064A | 0x066E..=0x066F | 0x0671..=0x06D5 | 0x06EE..=0x06EF
            | 0x06FA..=0x074F | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF
            | 0xFE70..=0xFEFF => Class::AL,
            // Hebrew, Syriac, Thaana, NKo, etc.
            0x0590..=0x05FF | 0x0780..=0x089F | 0xFB1D..=0xFB4F
            | 0x10800..=0x10FFF | 0x1E800..=0x1EFFF => Class::R,
            _ if c.is_alphabetic() => Class::L,
            _ => Class::ON,
        }
    }

    fn mirror(c: char) -> char {
        match c {
            '(' => ')', ')' => '(',
            '[' => ']', ']' => '[',
            '{' => '}', '}' => '{',
            '<' => '>', '>' => '<',
            '«' => '»', '»' => '«',
            '‹' => '›', '›' => '‹',
            '⟨' => '⟩', '⟩' => '⟨',
            '⟪' => '⟫', '⟫' => '⟪',
            _ => c,
        }
    }

    fn is_explicit_or_bn(c: Class) -> bool {
        matches!(c, Class::BN | Class::LRE | Class::RLE | Class::LRO | Class::RLO | Class::PDF | Class::LRI | Class::RLI | Class::FSI | Class::PDI)
    }

    pub(super) fn bidi(s: &str) -> Option<Bidi> {
        let chars: Vec<char> = s.chars().collect();
        let n = chars.len();
        if n == 0 || n > BIDI_MAX_CHARS {
            return None;
        }
        let orig: Vec<Class> = chars.iter().copied().map(classify).collect();
        // P2 / P3: paragraph embedding level from first strong character.
        let par_level: u8 = orig
            .iter()
            .find_map(|&c| match c {
                Class::L => Some(0),
                Class::R | Class::AL => Some(1),
                _ => None,
            })
            .unwrap_or(0);

        // X1–X8: explicit levels and overrides.
        let mut levels = vec![par_level; n];
        let mut types = orig.clone();
        let mut stack: Vec<(u8, Option<Class>)> = Vec::new();
        let (mut cur_level, mut cur_ovr) = (par_level, None);
        for i in 0..n {
            match orig[i] {
                Class::RLE | Class::RLO => {
                    let next = (cur_level + 1) | 1;
                    if next <= 125 {
                        stack.push((cur_level, cur_ovr));
                        cur_level = next;
                        cur_ovr = if orig[i] == Class::RLO { Some(Class::R) } else { None };
                    }
                    levels[i] = cur_level;
                    types[i] = Class::BN;
                }
                Class::LRE | Class::LRO => {
                    let next = (cur_level + 2) & !1;
                    if next <= 125 {
                        stack.push((cur_level, cur_ovr));
                        cur_level = next;
                        cur_ovr = if orig[i] == Class::LRO { Some(Class::L) } else { None };
                    }
                    levels[i] = cur_level;
                    types[i] = Class::BN;
                }
                Class::PDF => {
                    if let Some((l, o)) = stack.pop() {
                        cur_level = l;
                        cur_ovr = o;
                    }
                    levels[i] = cur_level;
                    types[i] = Class::BN;
                }
                Class::B => {
                    levels[i] = par_level;
                }
                _ => {
                    levels[i] = cur_level;
                    if let Some(o) = cur_ovr {
                        if !is_explicit_or_bn(orig[i]) {
                            types[i] = o;
                        }
                    } else if is_explicit_or_bn(orig[i]) {
                        types[i] = Class::BN;
                    }
                }
            }
        }

        // Resolve weak and neutral types per level run.
        let mut start = 0;
        while start < n {
            let run_level = levels[start];
            let mut end = start + 1;
            while end < n && levels[end] == run_level {
                end += 1;
            }
            let prev_level = if start == 0 { par_level } else { levels[start - 1] };
            let next_level = if end == n { par_level } else { levels[end] };
            let sos = if run_level.max(prev_level) % 2 == 1 { Class::R } else { Class::L };
            let eos = if run_level.max(next_level) % 2 == 1 { Class::R } else { Class::L };

            // W1: NSM -> prev (or sos)
            let mut prev = sos;
            for i in start..end {
                if types[i] == Class::BN {
                    continue;
                }
                if types[i] == Class::NSM {
                    types[i] = prev;
                } else {
                    prev = types[i];
                }
            }
            // W2: EN -> AN if last strong was AL
            let mut last_strong = sos;
            for i in start..end {
                match types[i] {
                    Class::L | Class::R | Class::AL => last_strong = types[i],
                    Class::EN if last_strong == Class::AL => types[i] = Class::AN,
                    _ => {}
                }
            }
            // W3: AL -> R
            for i in start..end {
                if types[i] == Class::AL {
                    types[i] = Class::R;
                }
            }
            // W4: ES/CS between EN..EN or CS between AN..AN
            for i in start..end {
                if types[i] == Class::ES || types[i] == Class::CS {
                    let p = (start..i).rev().find(|&j| types[j] != Class::BN).map(|j| types[j]);
                    let nx = (i + 1..end).find(|&j| types[j] != Class::BN).map(|j| types[j]);
                    if p == Some(Class::EN) && nx == Some(Class::EN) {
                        types[i] = Class::EN;
                    } else if types[i] == Class::CS && p == Some(Class::AN) && nx == Some(Class::AN) {
                        types[i] = Class::AN;
                    }
                }
            }
            // W5: ET adjacent to EN -> EN
            for i in start..end {
                if types[i] == Class::ET {
                    let left_en = (start..i)
                        .rev()
                        .find(|&j| !matches!(types[j], Class::ET | Class::BN))
                        .is_some_and(|j| types[j] == Class::EN);
                    let right_en = (i + 1..end)
                        .find(|&j| !matches!(types[j], Class::ET | Class::BN))
                        .is_some_and(|j| types[j] == Class::EN);
                    if left_en || right_en {
                        types[i] = Class::EN;
                    }
                }
            }
            // W6: remaining ES, ET, CS -> ON
            for i in start..end {
                if matches!(types[i], Class::ES | Class::ET | Class::CS) {
                    types[i] = Class::ON;
                }
            }
            // W7: EN -> L if last strong was L
            let mut last_strong = sos;
            for i in start..end {
                match types[i] {
                    Class::L | Class::R => last_strong = types[i],
                    Class::EN if last_strong == Class::L => types[i] = Class::L,
                    _ => {}
                }
            }
            // N1 / N2: neutrals
            let strong_dir = |c: Class| -> Option<Class> {
                match c {
                    Class::L => Some(Class::L),
                    Class::R | Class::EN | Class::AN => Some(Class::R),
                    _ => None,
                }
            };
            let embed_dir = if run_level % 2 == 1 { Class::R } else { Class::L };
            let mut i = start;
            while i < end {
                if strong_dir(types[i]).is_some() {
                    i += 1;
                    continue;
                }
                let mut j = i + 1;
                while j < end && strong_dir(types[j]).is_none() {
                    j += 1;
                }
                let left = (start..i).rev().find_map(|k| strong_dir(types[k])).unwrap_or(sos);
                let right = (j..end).find_map(|k| strong_dir(types[k])).unwrap_or(eos);
                let resolved = if left == right { left } else { embed_dir };
                for k in i..j {
                    if types[k] != Class::BN {
                        types[k] = resolved;
                    }
                }
                i = j;
            }
            // I1 / I2: implicit levels
            for i in start..end {
                if run_level % 2 == 0 {
                    match types[i] {
                        Class::R => levels[i] = run_level + 1,
                        Class::AN | Class::EN => levels[i] = run_level + 2,
                        _ => {}
                    }
                } else {
                    match types[i] {
                        Class::L | Class::EN | Class::AN => levels[i] = run_level + 1,
                        _ => {}
                    }
                }
            }
            start = end;
        }

        // L1: trailing whitespace/separators reset to paragraph level.
        for i in (0..n).rev() {
            if matches!(orig[i], Class::WS | Class::S | Class::B) || is_explicit_or_bn(orig[i]) {
                levels[i] = par_level;
            } else {
                break;
            }
        }

        // L2: reverse contiguous runs from max_level down to min_odd.
        let mut visual: Vec<usize> = (0..n).collect();
        let max_level = *levels.iter().max().unwrap_or(&0);
        let min_odd = levels.iter().copied().filter(|&l| l % 2 == 1).min().unwrap_or(max_level + 1);
        for lvl in (min_odd..=max_level).rev() {
            let mut i = 0;
            while i < n {
                if levels[visual[i]] >= lvl {
                    let mut j = i + 1;
                    while j < n && levels[visual[j]] >= lvl {
                        j += 1;
                    }
                    visual[i..j].reverse();
                    i = j;
                } else {
                    i += 1;
                }
            }
        }

        // L4: mirroring at odd levels.
        let mirrored: Vec<char> = chars
            .iter()
            .enumerate()
            .map(|(i, &c)| if levels[i] % 2 == 1 { mirror(c) } else { c })
            .collect();

        Some(Bidi { levels, visual, mirrored })
    }
}

#[cfg(test)]
mod fallback_bidi_tests {
    use super::fallback_bidi::bidi;

    #[test]
    fn arabic_word_reads_right_to_left() {
        let b = bidi("سلام").unwrap();
        assert_eq!(b.levels, vec![1, 1, 1, 1]);
        assert_eq!(b.visual, vec![3, 2, 1, 0]);
    }

    #[test]
    fn latin_line_keeps_order_and_reverses_arabic() {
        let s = "Breaking Bad: الحلقة 2";
        let b = bidi(s).unwrap();
        let two = s.chars().position(|c| c == '2').unwrap();
        let first_ar = s.chars().position(|c| c == 'ا').unwrap();
        assert!(b.levels[..first_ar].iter().all(|&l| l == 0), "{:?}", b.levels);
        assert_eq!(b.levels[two], 2);
        assert_eq!(&b.visual[..first_ar], &(0..first_ar).collect::<Vec<_>>()[..]);
        assert_eq!(b.visual[first_ar], two);
        assert_eq!(*b.visual.last().unwrap(), first_ar);
    }

    #[test]
    fn arabic_line_takes_direction_from_first_letter() {
        let s = "الموسم 2";
        let b = bidi(s).unwrap();
        assert_eq!(b.visual[0], s.chars().position(|c| c == '2').unwrap());
        assert_eq!(*b.visual.last().unwrap(), 0);
    }

    #[test]
    fn leading_rlm_makes_latin_led_line_rtl() {
        let s = "\u{200F}Netflix عرض";
        let b = bidi(s).unwrap();
        let n = s.chars().position(|c| c == 'N').unwrap();
        assert_eq!(b.levels[n], 2);
        assert_eq!(b.visual[0], s.chars().position(|c| c == 'ض').unwrap());
        let latin: Vec<usize> = b.visual.iter().copied().filter(|&i| (n..n + 7).contains(&i)).collect();
        assert_eq!(latin, (n..n + 7).collect::<Vec<_>>());
        assert_eq!(*b.visual.last().unwrap(), 0);
    }

    #[test]
    fn brackets_mirror_inside_rtl_text() {
        let b = bidi("(سلام)").unwrap();
        assert_eq!(b.levels, vec![1; 6]);
        assert_eq!(b.mirrored[0], ')');
        assert_eq!(b.mirrored[5], '(');
        assert_eq!(b.visual, vec![5, 4, 3, 2, 1, 0]);
    }

    #[test]
    fn trailing_spaces_return_to_paragraph_level() {
        let b = bidi("abc سلام  ").unwrap();
        assert_eq!(&b.levels[8..], &[0, 0]);
    }
}

#[cfg(test)]
mod native_tests {
    //! Against the HOST build of the bundle (`make libass-host` stages `pkg/libass-plx-host.so.0`)
    //! and the shipped faces in `pkg/`. Ignored by default like `plx_media`'s native ASS tests;
    //! `make check-ass` runs them with `--include-ignored`.
    use super::*;

    const NEEDS: &str = "needs pkg/libass-plx-host.so.0 (make libass-host)";

    fn pkg(name: &str) -> std::path::PathBuf {
        asset_dir().join(name)
    }

    fn face(name: &str, px: i32) -> Face {
        assert!(available(), "the shaping library did not load from {}", asset_dir().display());
        Face::open(&pkg(name), px).unwrap_or_else(|| panic!("{name} did not open at {px} px"))
    }

    fn idx(s: &str, c: char) -> usize {
        s.chars().position(|x| x == c).unwrap()
    }

    /// Columns of `run` holding any ink, left to right.
    fn inked_columns(run: &Shaped) -> Vec<bool> {
        (0..run.w as usize)
            .map(|x| (0..run.h as usize).any(|y| run.alpha[y * run.w as usize + x] > 24))
            .collect()
    }

    /// The topmost inked row, or `h` for a blank box.
    fn ink_top(run: &Shaped) -> usize {
        (0..run.h as usize)
            .find(|&y| (0..run.w as usize).any(|x| run.alpha[y * run.w as usize + x] > 24))
            .unwrap_or(run.h as usize)
    }

    #[test]
    #[ignore = "needs pkg/libass-plx-host.so.0 (make libass-host)"]
    fn an_arabic_word_reads_right_to_left() {
        let _ = NEEDS;
        let b = bidi("سلام").expect("an Arabic word needs bidi");
        assert_eq!(b.levels, vec![1, 1, 1, 1]);
        assert_eq!(b.visual, vec![3, 2, 1, 0], "the first letter is drawn at the right");
    }

    /// UAX #9 by hand: the paragraph is left to right (first strong is `B`). W2 turns the `2`
    /// after Arabic into an Arabic number, N1 puts the space before it at the Arabic level, I1
    /// lifts the number to 2. So the line draws as `Breaking Bad: 2 ةقلحلا`. Read right to left,
    /// the Arabic says "الحلقة 2" with its number where an Arabic reader expects it.
    #[test]
    #[ignore = "needs pkg/libass-plx-host.so.0 (make libass-host)"]
    fn a_latin_line_keeps_its_order_and_reverses_only_the_arabic() {
        let s = "Breaking Bad: الحلقة 2";
        let b = bidi(s).unwrap();
        let two = idx(s, '2');
        let first_ar = idx(s, 'ا');
        assert!(b.levels[..first_ar].iter().all(|&l| l == 0), "{:?}", b.levels);
        assert_eq!(b.levels[two], 2);
        assert_eq!(&b.visual[..first_ar], &(0..first_ar).collect::<Vec<_>>()[..]);
        assert_eq!(b.visual[first_ar], two, "the number sits left of the Arabic word");
        assert_eq!(*b.visual.last().unwrap(), first_ar, "the word's first letter is rightmost");
    }

    #[test]
    #[ignore = "needs pkg/libass-plx-host.so.0 (make libass-host)"]
    fn an_arabic_line_takes_its_direction_from_its_first_letter() {
        let s = "الموسم 2";
        let b = bidi(s).unwrap();
        assert_eq!(b.visual[0], idx(s, '2'), "in a right-to-left line the trailing number is leftmost");
        assert_eq!(*b.visual.last().unwrap(), 0);
    }

    /// A right-to-left mark in front makes the line right to left even when a Latin word opens it.
    /// `TextView` keeps a wrapped line in its paragraph's direction this way.
    #[test]
    #[ignore = "needs pkg/libass-plx-host.so.0 (make libass-host)"]
    fn a_leading_rlm_makes_a_latin_led_line_right_to_left() {
        let s = "\u{200F}Netflix عرض";
        let b = bidi(s).unwrap();
        let n = idx(s, 'N');
        assert_eq!(b.levels[n], 2);
        assert_eq!(b.visual[0], idx(s, 'ض'), "the Arabic word is at the left");
        let latin: Vec<usize> = b.visual.iter().copied().filter(|&i| (n..n + 7).contains(&i)).collect();
        assert_eq!(latin, (n..n + 7).collect::<Vec<_>>(), "the Latin word still reads left to right");
        assert_eq!(*b.visual.last().unwrap(), 0, "the mark is at the far right, where the line starts");
    }

    #[test]
    #[ignore = "needs pkg/libass-plx-host.so.0 (make libass-host)"]
    fn brackets_mirror_inside_right_to_left_text() {
        let b = bidi("(سلام)").unwrap();
        assert_eq!(b.levels, vec![1; 6]);
        assert_eq!(b.mirrored[0], ')');
        assert_eq!(b.mirrored[5], '(');
        assert_eq!(b.visual, vec![5, 4, 3, 2, 1, 0]);
    }

    #[test]
    #[ignore = "needs pkg/libass-plx-host.so.0 (make libass-host)"]
    fn trailing_spaces_return_to_the_paragraph_level() {
        let b = bidi("abc سلام  ").unwrap();
        assert_eq!(&b.levels[8..], &[0, 0], "rule L1");
    }

    /// Needs no library: the gate in front of FriBidi answers it.
    #[test]
    fn a_line_with_nothing_right_to_left_skips_the_library() {
        assert_eq!(bidi("Breaking Bad (2008) — Ünïcödé, Кириллица, 日本語"), None);
    }

    /// Joined Arabic has no gap inside a word: the connecting strokes run from the first inked
    /// column to the last. Unshaped isolated forms side by side leave empty columns between letters.
    #[test]
    #[ignore = "needs pkg/libass-plx-host.so.0 (make libass-host)"]
    fn arabic_letters_join() {
        for bold in [false, true] {
            let f = face(if bold { "appfont-arabic-bold.ttf" } else { "appfont-arabic.ttf" }, 28);
            let run = f.render("بببب", true).unwrap();
            let cols = inked_columns(&run);
            let (a, z) = (cols.iter().position(|&c| c).unwrap(), cols.iter().rposition(|&c| c).unwrap());
            assert!(cols[a..=z].iter().all(|&c| c), "bold={bold}: a gap inside a joined word: {cols:?}");
        }
    }

    /// Right to left, the FIRST letter is drawn at the RIGHT: alef is the tallest letter, so the
    /// top of the ink of "اب" (alef then beh) is in its right half, and of "با" in its left.
    #[test]
    #[ignore = "needs pkg/libass-plx-host.so.0 (make libass-host)"]
    fn a_right_to_left_run_starts_at_the_right() {
        let f = face("appfont-arabic.ttf", 40);
        for (s, right) in [("اب", true), ("با", false)] {
            let run = f.render(s, true).unwrap();
            let top = ink_top(&run);
            let xs: Vec<usize> = (0..run.w as usize).filter(|&x| run.alpha[top * run.w as usize + x] > 24).collect();
            let mid = xs.iter().sum::<usize>() / xs.len();
            assert_eq!(mid > run.w as usize / 2, right, "{s}: alef's top at x={mid} of {}", run.w);
        }
    }

    /// Hebrew has no joining, so a right-to-left run is exactly the reversed left-to-right one.
    #[test]
    #[ignore = "needs pkg/libass-plx-host.so.0 (make libass-host)"]
    fn a_hebrew_run_is_its_letters_in_reverse() {
        let f = face("appfont-hebrew.ttf", 32);
        let rtl = f.render("שלום", true).unwrap();
        let ltr = f.render("םולש", false).unwrap();
        assert_eq!((rtl.w, rtl.h, rtl.ascent), (ltr.w, ltr.h, ltr.ascent));
        assert!(rtl.alpha == ltr.alpha, "RTL shaping is not the reversed LTR drawing");
    }

    /// Vowel marks are positioned by the font, not dropped: the vowelled word inks higher than the
    /// bare one, and the box grows to hold it rather than cutting it.
    #[test]
    #[ignore = "needs pkg/libass-plx-host.so.0 (make libass-host)"]
    fn vowel_marks_are_drawn_above_and_never_clipped() {
        let f = face("appfont-arabic.ttf", 32);
        let bare = f.render("محمد", true).unwrap();
        let marked = f.render("مُحَمَّد", true).unwrap();
        let rise = |r: &Shaped| r.ascent as i64 - ink_top(r) as i64;
        assert!(rise(&marked) > rise(&bare), "marks did not rise above the letters");
        assert_eq!(bare.w, marked.w, "marks advance nothing");
    }

    #[test]
    #[ignore = "needs pkg/libass-plx-host.so.0 (make libass-host)"]
    fn measure_and_render_agree_on_the_box() {
        for (name, s) in [
            ("appfont-arabic.ttf", "مسلسلات عربية ٢٠٢٤"),
            ("appfont-arabic-bold.ttf", "لا إله"),
            ("appfont-hebrew.ttf", "סדרות טלוויזיה"),
            ("appfont-hebrew-bold.ttf", "שָׁלוֹם"),
        ] {
            for px in [22, 28, 40, 72] {
                let f = face(name, px);
                let m = f.measure(s, true).unwrap();
                let r = f.render(s, true).unwrap();
                assert_eq!((m.w, m.h, m.ascent), (r.w, r.h, r.ascent), "{name} {px}px {s}");
                assert!(m.alpha.is_empty());
                assert_eq!(r.alpha.len(), (r.w * r.h) as usize);
            }
        }
    }

    #[test]
    #[ignore = "needs pkg/libass-plx-host.so.0 (make libass-host)"]
    fn the_box_is_the_ink_not_the_faces_line_box() {
        let px = 40;
        let f = face("appfont-arabic.ttf", px);
        let alef = f.render("ا", true).unwrap();
        // alef is 0.760 em tall and sits on the baseline: its box is its stroke, give or take a
        // row of anti-aliasing, nowhere near Noto Kufi's 1.282 em ascender or 0.615 em descender
        assert!((alef.ascent - (0.760 * px as f32) as i32).abs() <= 1, "alef ascent {}", alef.ascent);
        assert!(alef.h - alef.ascent <= 1, "alef reaches {} rows below", alef.h - alef.ascent);
        // a final yeh descends about 0.45 em, deeper than Inter's 0.241 em descender
        let yeh = f.render("في", true).unwrap();
        assert!(yeh.h - yeh.ascent >= (0.40 * px as f32) as i32, "yeh below {}", yeh.h - yeh.ascent);
        let spaces = f.render("   ", true).unwrap();
        assert!(spaces.w > 0, "spaces advance");
        assert_eq!(spaces.h, 0, "and draw nothing");
        assert!(spaces.alpha.is_empty());
    }

    #[test]
    #[ignore = "needs pkg/libass-plx-host.so.0 (make libass-host)"]
    fn the_facade_refuses_what_it_cannot_do() {
        assert!(available());
        assert!(Face::open(&pkg("appfont-arabic.ttf"), 0).is_none());
        assert!(Face::open(&pkg("appfont-arabic.ttf"), 513).is_none());
        assert!(Face::open(&pkg("no-such-face.ttf"), 28).is_none());
        let f = face("appfont-arabic.ttf", 28);
        assert!(f.measure(&"ب".repeat(2049), true).is_none(), "a run over 4096 bytes");
        let empty = f.measure("", true).unwrap();
        assert_eq!(empty.w, 0);
        let n = 0;
        let r = unsafe {
            plx_ass_text_bidi([0x0628u32].as_ptr(), n, [0u8].as_mut_ptr(), [0i32].as_mut_ptr(),
                              [0u32].as_mut_ptr())
        };
        assert_eq!(r, -1);
    }
}
