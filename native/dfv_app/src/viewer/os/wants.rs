//! What the user has set in Windows for all programs: a contrast theme (its colours
//! are the system's then) and the size of the text ("Text size" under Accessibility,
//! which Windows leaves to each program). Both are only read. Windows says when they
//! change (`WM_SETTINGCHANGE`, `WM_SYSCOLORCHANGE`, `WM_THEMECHANGED`; the size of the
//! text not always, so it is looked at again when the program comes to the front).

use core::ffi::c_void;

use windows::Win32::Graphics::Gdi::{
    GetSysColor, COLOR_BTNFACE, COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT, SYS_COLOR_INDEX,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_GETHIGHCONTRAST, SPI_GETSCREENREADER, SYSTEM_PARAMETERS_INFO_ACTION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

use crate::viewer::lazy::Lib;
use crate::viewer::ui::style::{Table, Wants};

/// (It is in every process, and has the registry's functions: advapi32 isn't needed.)
static KERNELBASE: Lib = Lib::new("kernelbase.dll");

pub fn wants() -> Wants {
    Wants { contrast: contrast(), text: text(percent()) }
}

/// A screen reader has said that it runs.
pub fn reader_runs() -> bool {
    let mut on = 0i32;
    ask(SPI_GETSCREENREADER, 0, (&mut on as *mut i32).cast()) && on != 0
}

/// `into`: what `what` is written to, of the kind and size that it wants.
fn ask(what: SYSTEM_PARAMETERS_INFO_ACTION, size: u32, into: *mut c_void) -> bool {
    // SAFETY: the callers' own memory, of the size that this setting has.
    unsafe { SystemParametersInfoW(what, size, Some(into), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) }.is_ok()
}

fn contrast() -> Option<Table> {
    /// HIGHCONTRASTW. (The crate has it behind a feature nothing else needs.)
    #[repr(C)]
    struct HighContrast {
        size: u32,
        flags: u32,
        scheme: *mut u16,
    }
    /// HCF_HIGHCONTRASTON
    const ON: u32 = 1;
    let size = std::mem::size_of::<HighContrast>() as u32;
    let mut h = HighContrast { size, flags: 0, scheme: std::ptr::null_mut() };
    (ask(SPI_GETHIGHCONTRAST, size, (&mut h as *mut HighContrast).cast()) && h.flags & ON != 0).then(table)
}

/// The system's colours.
fn table() -> Table {
    let colour = |index: SYS_COLOR_INDEX| {
        // SAFETY: no pointers.
        let c = unsafe { GetSysColor(index) };
        [c as u8, (c >> 8) as u8, (c >> 16) as u8]
    };
    Table {
        window: colour(COLOR_WINDOW),
        text: colour(COLOR_WINDOWTEXT),
        button: colour(COLOR_BTNFACE),
        dim: colour(COLOR_GRAYTEXT),
        highlight: colour(COLOR_HIGHLIGHT),
        picked: colour(COLOR_HIGHLIGHTTEXT),
    }
}

/// "Text size" in percent; None: nobody has ever changed it.
fn percent() -> Option<u32> {
    type RegGetValueW = unsafe extern "system" fn(isize, *const u16, *const u16, u32, *mut u32, *mut c_void, *mut u32) -> i32;
    /// HKEY_CURRENT_USER, RRF_RT_REG_DWORD
    const USER: isize = 0x8000_0001u32 as i32 as isize;
    const DWORD: u32 = 0x10;
    let get = KERNELBASE.proc(b"RegGetValueW\0")?;
    // SAFETY: the function of that name.
    let get: RegGetValueW = unsafe { std::mem::transmute(get) };
    let (mut value, mut size) = (0u32, 4u32);
    let (key, name) = (super::win::wide(r"Software\Microsoft\Accessibility"), super::win::wide("TextScaleFactor"));
    // SAFETY: NUL-terminated names, and room for the four bytes that are asked for.
    let r = unsafe { get(USER, key.as_ptr(), name.as_ptr(), DWORD, std::ptr::null_mut(), (&mut value as *mut u32).cast(), &mut size) };
    (r == 0).then_some(value)
}

/// As a factor. Windows' slider goes from 100 to 225.
fn text(percent: Option<u32>) -> f64 {
    percent.unwrap_or(100).clamp(100, 225) as f64 / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (What is set on this PC is only read; whatever it is.)
    #[test]
    fn they_can_be_read() {
        let w = wants();
        assert!((1.0..=2.25).contains(&w.text), "{w:?}");
        assert_eq!(w, wants());
        assert!(KERNELBASE.loaded());
        println!("{w:?}, a reader runs: {}, now {:?}", reader_runs(), table());
    }

    #[test]
    fn the_size_of_the_text() {
        assert_eq!([None, Some(100), Some(150), Some(225), Some(0), Some(9999)].map(text), [1.0, 1.0, 1.5, 2.25, 1.0, 2.25]);
    }

    /// How long the start waits for it. (Its thread is one with windows by then: that,
    /// which takes longer, is not counted here.)
    #[test]
    #[ignore = "a measurement"]
    fn how_long_it_takes() {
        // SAFETY: a colour of the system's; and whether a window that isn't one is.
        let _ = unsafe { (GetSysColor(COLOR_WINDOW), windows::Win32::UI::WindowsAndMessaging::IsWindow(None)) };
        let t = std::time::Instant::now();
        ask(SPI_GETSCREENREADER, 0, (&mut 0i32 as *mut i32).cast());
        println!("a thread that is new to windows, and one setting: {:?}", t.elapsed());
        for _ in 0..3 {
            let t = std::time::Instant::now();
            let _ = contrast();
            let colours = t.elapsed();
            percent();
            println!("the contrast theme {colours:?}, with the text's size {:?}", t.elapsed());
        }
    }
}
