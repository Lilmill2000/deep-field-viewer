//! Linux around the window: the folders, and what winit doesn't know of X11
//! and Wayland.

use std::ffi::OsString;
use std::path::PathBuf;

use super::Dirs;
#[cfg(not(test))]
pub use shown::{
    belongs_to, has_keyboard, in_full, loaded, makes_full, maximised_at_once, named, screens, show_again, unseen, when_lost,
};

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
    use std::collections::BTreeMap;
    use std::ffi::{c_char, c_int, c_long, c_ulong, c_void, CStr};
    use std::path::Path;
    use std::sync::OnceLock;

    use ::winit::event_loop::ActiveEventLoop;
    use ::winit::platform::startup_notify::EventLoopExtStartupNotify;
    use ::winit::platform::wayland::WindowAttributesWayland;
    use ::winit::platform::x11::{WindowAttributesX11, WindowType};
    use ::winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
    use ::winit::window::{Window, WindowAttributes};
    use x11rb::connection::Connection as _;
    use x11rb::protocol::randr::ConnectionExt as _;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};
    use x11rb::xcb_ffi::XCBConnection;

    use super::super::winit::Output;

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

    /// What winit has no call for: libX11, with the display and the window it has there.
    struct X11 {
        lib: *mut c_void,
        display: *mut c_void,
        window: c_ulong,
    }

    impl X11 {
        /// None: not on X11.
        fn of(window: &dyn Window) -> Option<X11> {
            let (display, window) = (window.rwh_06_display_handle().display_handle().ok()?, window.rwh_06_window_handle().window_handle().ok()?);
            let (RawDisplayHandle::Xlib(display), RawWindowHandle::Xlib(window)) = (display.as_raw(), window.as_raw()) else { return None };
            // SAFETY: a name; the library is loaded, as winit has the display from it.
            let lib = unsafe { libc::dlopen(c"libX11.so.6".as_ptr(), libc::RTLD_LAZY | libc::RTLD_NOLOAD) };
            (!lib.is_null()).then_some(X11 { lib, display: display.display?.as_ptr(), window: window.window })
        }

        fn function(&self, name: &CStr) -> Option<*mut c_void> {
            // SAFETY: an open library and a name.
            Some(unsafe { libc::dlsym(self.lib, name.as_ptr()) }).filter(|f| !f.is_null())
        }
    }

    impl Drop for X11 {
        fn drop(&mut self) {
            // SAFETY: opened in `of`; winit has it open, too.
            unsafe { libc::dlclose(self.lib) };
        }
    }

    /// On X11: the desktop keeps `window` in front of `owner`, and out of its list
    /// of windows. (Wayland and macOS are told as it is made.)
    pub fn belongs_to(window: &dyn Window, owner: &dyn Window) {
        let (Some(x), Some(owner)) = (X11::of(window), X11::of(owner)) else { return };
        let Some(set) = x.function(c"XSetTransientForHint") else { return };
        // SAFETY: the function with its own types, on winit's display and two of its windows.
        unsafe {
            let set: unsafe extern "C" fn(*mut c_void, c_ulong, c_ulong) -> c_int = std::mem::transmute(set);
            set(x.display, x.window, owner.window);
        }
    }

    /// On X11: `window`, not shown yet, is maximised when it is. (winit asks for that
    /// after it has shown it: the desktop makes room for it twice, and it is seen.)
    pub fn maximised_at_once(window: &dyn Window) {
        const XA_ATOM: c_ulong = 4;
        let Some(x) = X11::of(window) else { return };
        let (Some(atom), Some(change)) = (x.function(c"XInternAtoms"), x.function(c"XChangeProperty")) else { return };
        let names = [c"_NET_WM_STATE", c"_NET_WM_STATE_MAXIMIZED_VERT", c"_NET_WM_STATE_MAXIMIZED_HORZ"].map(CStr::as_ptr);
        let mut atoms = [0 as c_ulong; 3];
        // SAFETY: the functions with their own types, on winit's display and its
        // window; three names and room for three numbers; two numbers of "32 bits",
        // which to libX11 are `long`s, for the window's state (mode 0: in its place).
        unsafe {
            type Atoms = unsafe extern "C" fn(*mut c_void, *const *const c_char, c_int, c_int, *mut c_ulong) -> c_int;
            type Change = unsafe extern "C" fn(*mut c_void, c_ulong, c_ulong, c_ulong, c_int, c_int, *const c_ulong, c_int) -> c_int;
            let (atom, change): (Atoms, Change) = (std::mem::transmute(atom), std::mem::transmute(change));
            if atom(x.display, names.as_ptr(), 3, 0, atoms.as_mut_ptr()) != 0 {
                change(x.display, x.window, atoms[0], XA_ATOM, 32, 0, atoms[1..].as_ptr(), 2);
            }
        }
    }

    /// On X11: nothing of `window` can be seen, as it is minimised or on another of the
    /// user's desktops: it is not mapped then, or it says so itself.
    pub fn unseen(window: &dyn Window) -> bool {
        /// `XWindowAttributes`, 136 bytes: its `map_state`, and room for the rest.
        #[repr(C, align(8))]
        struct Attributes {
            before: [u8; 92],
            map_state: c_int,
            after: [u8; 104],
        }
        const VIEWABLE: c_int = 2;
        let Some(x) = X11::of(window) else { return false };
        let Some(read) = x.function(c"XGetWindowAttributes") else { return false };
        let mut a = Attributes { before: [0; 92], map_state: VIEWABLE, after: [0; 104] };
        // SAFETY: the function with its own types, on winit's display and its window,
        // and more room than it writes (0: it wrote nothing).
        let read = unsafe {
            let read: unsafe extern "C" fn(*mut c_void, c_ulong, *mut Attributes) -> c_int = std::mem::transmute(read);
            read(x.display, x.window, &mut a) != 0
        };
        read && a.map_state != VIEWABLE || window.is_minimized() == Some(true)
    }

    /// On X11: `window` was to be shown, and nothing of it has come onto the screen. If
    /// no window manager has taken it on, that is asked for again. (One that is only
    /// just starting loses the first word: openbox does.) False: one has, or this isn't X11.
    pub fn show_again(window: &dyn Window) -> bool {
        let Some(x) = X11::of(window) else { return false };
        let (Some(atom), Some(read), Some(map), Some(flush)) =
            (x.function(c"XInternAtom"), x.function(c"XGetWindowProperty"), x.function(c"XMapWindow"), x.function(c"XFlush"))
        else {
            return false;
        };
        // SAFETY: the functions with their own types, on winit's display and its window;
        // of the property nothing is read but whether it is there (its type, else 0).
        unsafe {
            type Atom = unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> c_ulong;
            type Read = unsafe extern "C" fn(
                *mut c_void, c_ulong, c_ulong, c_long, c_long, c_int, c_ulong, *mut c_ulong, *mut c_int, *mut c_ulong, *mut c_ulong, *mut *mut c_void,
            ) -> c_int;
            let (atom, read): (Atom, Read) = (std::mem::transmute(atom), std::mem::transmute(read));
            let map: unsafe extern "C" fn(*mut c_void, c_ulong) -> c_int = std::mem::transmute(map);
            let flush: unsafe extern "C" fn(*mut c_void) -> c_int = std::mem::transmute(flush);
            let state = atom(x.display, c"WM_STATE".as_ptr(), 0);
            let (mut kind, mut format, mut n, mut left, mut data) = (0, 0, 0, 0, std::ptr::null_mut());
            read(x.display, x.window, state, 0, 0, 0, 0, &mut kind, &mut format, &mut n, &mut left, &mut data);
            if !data.is_null() {
                if let Some(free) = x.function(c"XFree") {
                    let free: unsafe extern "C" fn(*mut c_void) -> c_int = std::mem::transmute(free);
                    free(data);
                }
            }
            if kind == 0 {
                map(x.display, x.window);
                flush(x.display);
            }
            kind == 0
        }
    }

    /// winit's connection to the X server, for requests with an answer, and its root
    /// window. None: not on X11.
    fn server(display: &dyn HasDisplayHandle) -> Option<(XCBConnection, u32)> {
        let Ok(RawDisplayHandle::Xlib(x)) = display.display_handle().map(|h| h.as_raw()) else { return None };
        // SAFETY: a library that winit has loaded and keeps, a function of it with its own
        // types, on winit's display; the connection stays winit's (`false`), and what is
        // made of it here goes before `display` does.
        let c = unsafe {
            let lib = libc::dlopen(c"libX11-xcb.so.1".as_ptr(), libc::RTLD_LAZY | libc::RTLD_NOLOAD);
            if lib.is_null() {
                return None;
            }
            let get = libc::dlsym(lib, c"XGetXCBConnection".as_ptr());
            libc::dlclose(lib);
            if get.is_null() {
                return None;
            }
            let get: unsafe extern "C" fn(*mut c_void) -> *mut c_void = std::mem::transmute(get);
            XCBConnection::from_raw_xcb_connection(get(x.display?.as_ptr()), false).ok()?
        };
        let root = c.setup().roots.get(x.screen as usize)?.root;
        Some((c, root))
    }

    /// `atom` is in the list that is `window`'s `property`.
    fn lists(c: &XCBConnection, window: u32, property: &str, atom: &str) -> Option<bool> {
        let [property, atom] = [property, atom].map(|n| c.intern_atom(false, n.as_bytes()).ok());
        let (property, atom) = (property?.reply().ok()?.atom, atom?.reply().ok()?.atom);
        let r = c.get_property(false, window, property, AtomEnum::ATOM, 0, 4096).ok()?.reply().ok()?;
        let has = r.value32().is_some_and(|mut all| all.any(|a| a == atom));
        Some(has)
    }

    /// On X11: `window` is in full screen, as its window manager says.
    pub fn in_full(window: &dyn Window) -> Option<bool> {
        let (c, _) = server(window.rwh_06_display_handle())?;
        let Ok(RawWindowHandle::Xlib(w)) = window.rwh_06_window_handle().window_handle().map(|h| h.as_raw()) else { return None };
        lists(&c, w.window as u32, "_NET_WM_STATE", "_NET_WM_STATE_FULLSCREEN")
    }

    /// Somebody makes a window as large as the screen when it asks for that: on X11
    /// there may be no window manager, or one that doesn't know the word.
    pub fn makes_full(window: &dyn Window) -> bool {
        let Some((c, root)) = server(window.rwh_06_display_handle()) else { return true };
        lists(&c, root, "_NET_SUPPORTED", "_NET_WM_STATE_FULLSCREEN") == Some(true)
    }

    /// The screens with winit's numbers `ids`, as they stand: how large each is, and at
    /// which scale, where winit has only a whole one, and whether that is certain
    /// (Wayland). (winit's size is that of the screen's mode: of one lying down.)
    pub fn screens(display: &dyn HasDisplayHandle, ids: &[u64]) -> BTreeMap<u64, ((i32, i32), Option<f64>, Option<i32>)> {
        if let Ok(RawDisplayHandle::Wayland(_)) = display.display_handle().map(|h| h.as_raw()) {
            let said = outputs::ask().unwrap_or_default();
            let all = said.into_iter().filter(|(_, o)| o.mode.0 > 0 && o.mode.1 > 0);
            return all.map(|(n, o)| (n as u64, o.covered(), o.certain())).map(|(n, (size, scale), certain)| (n, (size, Some(scale), certain))).collect();
        }
        let Some((c, _)) = server(display) else { return BTreeMap::new() };
        let size = |id: u64| {
            let r = c.randr_get_crtc_info(id as u32, 0).ok()?.reply().ok()?;
            (r.width > 0 && r.height > 0).then_some((id, ((r.width as i32, r.height as i32), None, None)))
        };
        ids.iter().filter_map(|id| size(*id)).collect()
    }

    /// What a Wayland desktop says of its screens, over a connection of its own: on
    /// winit's the desktop would tell winit's windows of these outputs too, and winit
    /// doesn't know them.
    mod outputs {
        use std::collections::BTreeMap;

        use wayland_client::protocol::wl_output::{self, Mode, Transform, WlOutput};
        use wayland_client::protocol::wl_registry::{self, WlRegistry};
        use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
        use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_manager_v1::{self, ZxdgOutputManagerV1};
        use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_v1::{self, ZxdgOutputV1};

        use super::Output;

        #[derive(Default)]
        struct Told {
            manager: Option<ZxdgOutputManagerV1>,
            outputs: Vec<(u32, WlOutput)>,
            said: BTreeMap<u32, Output>,
            /// It has what winit needs for a scale between two whole ones: this many of two.
            between: usize,
        }

        /// By the numbers the desktop gives them, winit's too: two questions and their
        /// answers. None: no second connection (the one there is came as a socket).
        pub fn ask() -> Option<BTreeMap<u32, Output>> {
            let c = Connection::connect_to_env().ok()?;
            let mut queue = c.new_event_queue();
            let (hand, mut told) = (queue.handle(), Told::default());
            c.display().get_registry(&hand, ());
            queue.roundtrip(&mut told).ok()?;
            for (manager, (name, output)) in told.manager.iter().flat_map(|m| told.outputs.iter().map(move |o| (m, o))) {
                manager.get_xdg_output(output, &hand, *name);
            }
            queue.roundtrip(&mut told).ok()?;
            let between = told.between == 2;
            Some(told.said.into_iter().map(|(n, o)| (n, Output { between, ..o })).collect())
        }

        impl Dispatch<WlRegistry, ()> for Told {
            fn event(told: &mut Told, all: &WlRegistry, e: wl_registry::Event, _: &(), _: &Connection, hand: &QueueHandle<Told>) {
                let wl_registry::Event::Global { name, interface, version } = e else { return };
                match &*interface {
                    "wl_output" => told.outputs.push((name, all.bind(name, version.min(3), hand, name))),
                    "wp_fractional_scale_manager_v1" | "wp_viewporter" => told.between += 1,
                    "zxdg_output_manager_v1" => told.manager = Some(all.bind(name, version.min(3), hand, ())),
                    _ => {}
                }
            }
        }

        impl Dispatch<WlOutput, u32> for Told {
            fn event(told: &mut Told, _: &WlOutput, e: wl_output::Event, name: &u32, _: &Connection, _: &QueueHandle<Told>) {
                let o = told.said.entry(*name).or_default();
                match e {
                    wl_output::Event::Geometry { transform: WEnum::Value(t), .. } => {
                        o.turned = matches!(t, Transform::_90 | Transform::_270 | Transform::Flipped90 | Transform::Flipped270);
                    }
                    wl_output::Event::Mode { flags: WEnum::Value(f), width, height, .. } if f.contains(Mode::Current) => o.mode = (width, height),
                    wl_output::Event::Scale { factor } => o.whole = factor,
                    _ => {}
                }
            }
        }

        impl Dispatch<ZxdgOutputV1, u32> for Told {
            fn event(told: &mut Told, _: &ZxdgOutputV1, e: zxdg_output_v1::Event, name: &u32, _: &Connection, _: &QueueHandle<Told>) {
                if let zxdg_output_v1::Event::LogicalSize { width, height } = e {
                    told.said.entry(*name).or_default().logical = Some((width, height));
                }
            }
        }

        impl Dispatch<ZxdgOutputManagerV1, ()> for Told {
            fn event(_: &mut Told, _: &ZxdgOutputManagerV1, _: zxdg_output_manager_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Told>) {}
        }
    }

    /// On X11: `f` is called when the server has gone. libX11 hears of that, in whatever
    /// call of winit's, and the process ends then, whoever is still at work; without this
    /// it ends at once, with a line of libX11's.
    pub fn when_lost(display: &dyn HasDisplayHandle, f: fn()) {
        static LOST: OnceLock<fn()> = OnceLock::new();
        extern "C" fn lost(_: *mut c_void) -> c_int {
            if let Some(f) = LOST.get() {
                f();
            }
            // (Not `exit`: main.rs, `leave`.)
            // SAFETY: ends the process, and does nothing else.
            unsafe { libc::_exit(1) }
        }
        if !matches!(display.display_handle().map(|h| h.as_raw()), Ok(RawDisplayHandle::Xlib(_))) {
            return;
        }
        let _ = LOST.set(f);
        // SAFETY: the library is loaded, as winit has the display from it, and it keeps it;
        // the function with its own types, and one that never comes back, as it asks for.
        unsafe {
            let lib = libc::dlopen(c"libX11.so.6".as_ptr(), libc::RTLD_LAZY | libc::RTLD_NOLOAD);
            if lib.is_null() {
                return;
            }
            let set = libc::dlsym(lib, c"XSetIOErrorHandler".as_ptr());
            if !set.is_null() {
                let set: unsafe extern "C" fn(extern "C" fn(*mut c_void) -> c_int) -> *mut c_void = std::mem::transmute(set);
                set(lost);
            }
            libc::dlclose(lib);
        }
    }

    /// The C library's `setlocale`, for everybody in this program but the C library
    /// itself: the language stays "C", whatever is asked for. winit asks for the
    /// user's, only so that libX11 makes an input method as winit connects; a window
    /// has to ask for one, and none of the viewer's does; and in a language of UTF-8
    /// libX11 reads all of its ways to type an accent for that, 450 KB of text. The
    /// accents the viewer types come from libxkbcommon, which goes by `LANG`. (And a
    /// number's decimal point stays one in every C library.)
    #[no_mangle]
    extern "C" fn setlocale(_: c_int, _: *const c_char) -> *mut c_char {
        c"C".as_ptr().cast_mut()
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
