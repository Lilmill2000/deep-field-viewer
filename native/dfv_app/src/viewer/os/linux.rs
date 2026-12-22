//! Linux around the window: the folders, and what winit doesn't know of X11
//! and Wayland.

use std::ffi::OsString;
use std::path::PathBuf;

use super::Dirs;
#[cfg(not(test))]
pub use shown::{belongs_to, has_keyboard, loaded, named, PlainLocale};

/// The folder of the program's own files.
const NAME: &str = "deep-field-viewer";

/// The XDG folders (`XDG_CONFIG_HOME`, `XDG_CACHE_HOME`, or theirs in the home
/// folder). None: this user has no home, and nothing is kept.
pub fn dirs() -> Option<Dirs> {
    dirs_in(|name| std::env::var_os(name), std::env::home_dir())
}

fn dirs_in(var: impl Fn(&str) -> Option<OsString>, home: Option<PathBuf>) -> Option<Dirs> {
    let home = home.filter(|h| h.is_absolute());
    // ("All paths set in these environment variables must be absolute", or
    // else they are to be ignored.)
    let folder = |name: &str, own: &str| {
        let set = var(name).map(PathBuf::from).filter(|p| p.is_absolute());
        Some(set.or_else(|| Some(home.as_ref()?.join(own)))?.join(NAME))
    };
    Some(Dirs {
        settings: folder("XDG_CONFIG_HOME", ".config")?,
        cache: folder("XDG_CACHE_HOME", ".cache")?.join("previews"),
        temp: std::env::temp_dir(),
    })
}

/// This thread gives way to every other from now on: Linux has a `nice` for
/// each, and the disk goes by it too. A thread it starts has it as well, and
/// can't get rid of it: so the shared pool, whose threads others work with,
/// starts all of its own before.
pub fn give_way() {
    dfv_core::api::pool_start_all();
    // SAFETY: this thread's own (0), no pointers.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 10);
    }
}

#[cfg(not(test))]
mod shown {
    use std::ffi::{c_int, c_ulong, c_void, CStr, OsString};
    use std::path::Path;

    use ::winit::event_loop::ActiveEventLoop;
    use ::winit::platform::startup_notify::EventLoopExtStartupNotify;
    use ::winit::platform::wayland::WindowAttributesWayland;
    use ::winit::platform::x11::{WindowAttributesX11, WindowType};
    use ::winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
    use ::winit::window::{Window, WindowAttributes};

    /// What desktops know the program by: the name of its `.desktop` file.
    const ID: &str = "dfv";

    /// The window is this program's, and, when it is one started from a file
    /// manager, what that says about it: without its word some desktops leave a new
    /// window behind the others. `second`: a window that belongs to another.
    pub fn named(look: WindowAttributes, el: &dyn ActiveEventLoop, x11: bool, second: bool) -> WindowAttributes {
        let token = if second { None } else { el.read_token_from_env() };
        if x11 {
            let mut own = WindowAttributesX11::default().with_name(ID, ID);
            if second {
                own = own.with_x11_window_type(vec![WindowType::Dialog]);
            }
            if let Some(t) = token {
                own = own.with_activation_token(t);
            }
            return look.with_platform_attributes(Box::new(own));
        }
        let mut own = WindowAttributesWayland::default().with_name(ID, ID);
        if let Some(t) = token {
            own = own.with_activation_token(t);
        }
        look.with_platform_attributes(Box::new(own))
    }

    /// On X11: the desktop keeps `window` in front of `owner`, and out of its list
    /// of windows. (winit has no call for it; Wayland and macOS are told as it is made.)
    pub fn belongs_to(window: &dyn Window, owner: &dyn Window) {
        let id = |w: &dyn Window| match w.rwh_06_window_handle().window_handle().map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Xlib(h)) => Some(h.window),
            _ => None,
        };
        let display = match window.rwh_06_display_handle().display_handle().map(|h| h.as_raw()) {
            Ok(RawDisplayHandle::Xlib(h)) => h.display,
            _ => None,
        };
        let (Some(display), Some(window), Some(owner)) = (display, id(window), id(owner)) else { return };
        // SAFETY: libX11 is loaded, as winit has a display from it, and stays; its
        // function with its own types, on winit's display and two of its windows.
        unsafe {
            let lib = libc::dlopen(c"libX11.so.6".as_ptr(), libc::RTLD_LAZY | libc::RTLD_NOLOAD);
            if lib.is_null() {
                return;
            }
            let set = libc::dlsym(lib, c"XSetTransientForHint".as_ptr());
            if !set.is_null() {
                let set: unsafe extern "C" fn(*mut c_void, c_ulong, c_ulong) -> c_int = std::mem::transmute(set);
                set(display.as_ptr(), window, owner);
            }
            libc::dlclose(lib);
        }
    }

    /// While this is held the C library finds no language. winit has libX11 make
    /// an input method as it connects, though a window has to ask for one and none
    /// of the viewer's does; and in a language libX11 reads all of its ways to type
    /// an accent for that, 450 KB of text. The accents the viewer types come from
    /// libxkbcommon, which goes by `LANG` alone. (winit goes on without a language, too.)
    pub struct PlainLocale(Option<OsString>);

    impl PlainLocale {
        const NAME: &str = "LOCPATH";

        /// Only while there is no other thread, who might read the environment.
        pub fn begin() -> PlainLocale {
            let was = std::env::var_os(Self::NAME);
            std::env::set_var(Self::NAME, "/dev/null");
            PlainLocale(was)
        }
    }

    impl Drop for PlainLocale {
        fn drop(&mut self) {
            // (Its place in the environment is there: nothing is moved that
            // another thread may look through.)
            match self.0.take() {
                Some(v) => std::env::set_var(Self::NAME, v),
                None => std::env::remove_var(Self::NAME),
            }
        }
    }

    /// The libraries that read the keyboard are there, or which one is not: winit
    /// takes them for granted and panics. (It has them loaded next: nothing is lost.)
    pub fn has_keyboard(x11: bool) -> Result<(), String> {
        let all: [&CStr; 2] = [c"libxkbcommon.so.0", c"libxkbcommon-x11.so.0"];
        // SAFETY: names of libraries; loading them runs nothing but their own start.
        let lacks = all[..1 + x11 as usize].iter().find(|n| unsafe { libc::dlopen(n.as_ptr(), libc::RTLD_LAZY) }.is_null());
        lacks.map_or(Ok(()), |n| Err(format!("{} is missing", n.to_string_lossy())))
    }

    /// The names of the libraries loaded in this process now.
    pub fn loaded() -> Vec<String> {
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
        // (address perms offset device inode path)
        let files = maps.lines().filter_map(|l| l.find('/').map(|i| Path::new(&l[i..])));
        let mut all: Vec<String> = files.filter_map(|p| Some(p.file_name()?.to_string_lossy().into_owned())).filter(|n| n.contains(".so")).collect();
        all.sort();
        all.dedup();
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folders() {
        let of = |config: &str, cache: &str, home: Option<&str>| {
            let var = |name: &str| {
                let v = if name == "XDG_CONFIG_HOME" { config } else { cache };
                (!v.is_empty()).then(|| v.into())
            };
            dirs_in(var, home.map(Into::into)).map(|d| (d.settings.display().to_string(), d.cache.display().to_string()))
        };
        let both = |a: &str, b: &str| Some((a.to_string(), b.to_string()));
        assert_eq!(of("", "", Some("/home/u")), both("/home/u/.config/deep-field-viewer", "/home/u/.cache/deep-field-viewer/previews"));
        assert_eq!(of("/c", "/d", Some("/home/u")), both("/c/deep-field-viewer", "/d/deep-field-viewer/previews"));
        // Not absolute: as if not set.
        assert_eq!(of("c", "./d", Some("/home/u")), of("", "", Some("/home/u")));
        assert_eq!(of("/c", "/d", None), both("/c/deep-field-viewer", "/d/deep-field-viewer/previews"));
        assert_eq!(of("/c", "", None), None);
        assert_eq!(of("", "", Some("relative")), None);
    }
}
