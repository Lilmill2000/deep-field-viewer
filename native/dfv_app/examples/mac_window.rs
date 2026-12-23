//! What of macOS' files needs a window and the main thread, which the tests have not:
//! how long it takes to hand a change to the window server, what the screen then has,
//! and the menu bar. It opens windows: for GitHub's Macs (`native/ci/mac_window.py`),
//! not for one that somebody is using. On other systems it does nothing.
//!
//!     cargo run -p dfv_app --release --example mac_window -- FOLDER
//!
//! (The files are the program's own, with stand-ins for the few lines they
//! take from elsewhere.)
#![allow(dead_code, unused_imports)]

#[cfg(target_os = "macos")]
#[path = "../src/viewer/colour.rs"]
mod colour;
#[cfg(target_os = "macos")]
#[path = "../src/viewer/os/mac.rs"]
mod mac;
#[cfg(target_os = "macos")]
#[path = "../src/viewer/os/mac_present.rs"]
mod mac_present;
#[cfg(target_os = "macos")]
#[path = "../src/viewer/os/mac_sys.rs"]
mod mac_sys;
#[cfg(target_os = "macos")]
#[path = "../src/viewer/os/mac_text.rs"]
mod mac_text;
#[cfg(target_os = "macos")]
#[path = "../src/viewer/render.rs"]
mod render;
#[cfg(target_os = "macos")]
#[path = "../src/viewer/text.rs"]
mod text;
#[cfg(target_os = "macos")]
#[path = "../src/viewer/view.rs"]
mod view;

#[cfg(target_os = "macos")]
mod viewer {
    pub(crate) use crate::{colour, render, text, view};
    pub mod os {
        pub(crate) use crate::{mac, mac_present, mac_sys, mac_text};
    }
    pub mod chrome {
        use crate::render::Rect;
        /// As in the program.
        pub fn clip(r: Rect, bound: Rect) -> Rect {
            let (x0, y0) = (r.x.max(bound.x), r.y.max(bound.y));
            let (x1, y1) = ((r.x + r.w).min(bound.x + bound.w), (r.y + r.h).min(bound.y + bound.h));
            Rect { x: x0, y: y0, w: (x1 - x0).max(0), h: (y1 - y0).max(0) }
        }
    }
}
#[cfg(target_os = "macos")]
use viewer::os;

#[cfg(target_os = "macos")]
#[derive(Clone, Debug)]
pub struct Dirs {
    pub settings: std::path::PathBuf,
    pub cache: std::path::PathBuf,
    pub temp: std::path::PathBuf,
}

fn main() {
    #[cfg(target_os = "macos")]
    window::main();
}

#[cfg(target_os = "macos")]
mod window {
    use std::ffi::{c_void, CStr};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::ptr::{null, null_mut, NonNull};
    use std::sync::Mutex;
    use std::time::Instant;

    use crate::mac::{self, Heard};
    use crate::mac_present::Layer;
    use crate::mac_sys::{bytes, class, rect_of, send, string, CgRect, Id, Owned, Pool};
    use crate::mac_text::{srgb, BGRX};
    use crate::render::{BackBuffer, Rect};

    #[link(name = "AppKit", kind = "framework")]
    extern "C" {}

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFRunLoopDefaultMode: Id;
        fn CFRunLoopRunInMode(mode: Id, seconds: f64, after_one: u8) -> i32;
        fn CFDataCreate(allocator: Id, bytes: *const u8, n: isize) -> Id;
        fn CFURLCreateFromFileSystemRepresentation(allocator: Id, path: *const u8, n: isize, is_folder: u8) -> Id;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGDataProviderCreateWithCFData(data: Id) -> Id;
        fn CGImageCreate(w: usize, h: usize, bits: usize, of_pixel: usize, stride: usize, space: Id, layout: u32, from: Id, decode: *const f64, smooth: bool, intent: i32) -> Id;
    }

    static HEARD: Mutex<Vec<Heard>> = Mutex::new(Vec::new());

    fn hears(what: Heard) -> bool {
        HEARD.lock().unwrap().push(what);
        false // ("may it end now?" too)
    }

    fn heard() -> Vec<Heard> {
        std::mem::take(&mut HEARD.lock().unwrap())
    }

    fn wait(seconds: f64) {
        let _pool = Pool::new();
        // SAFETY: this thread's own loop, the main one.
        unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, seconds, 0) };
    }

    unsafe fn words(s: Id) -> String {
        String::from_utf8_lossy(bytes(send!(s, c"UTF8String"; *const std::ffi::c_char))).into_owned()
    }

    unsafe fn window(w: f64, h: f64) -> (Id, NonNull<c_void>) {
        const TITLED_AND_ALL: usize = 15;
        const BUFFERED: usize = 2;
        let win = send!(class(c"NSWindow"), c"alloc"; Id);
        let r = CgRect { x: 40.0, y: 40.0, w, h };
        let win = send!(win, c"initWithContentRect:styleMask:backing:defer:", r => CgRect, TITLED_AND_ALL => usize, BUFFERED => usize, false => bool; Id);
        send!(win, c"setReleasedWhenClosed:", false => bool; ());
        send!(win, c"orderFrontRegardless"; ());
        let view = NonNull::new(send!(win, c"contentView"; Id)).unwrap();
        wait(0.3);
        (win, view)
    }

    fn told(what: &str, mut ms: Vec<f64>) {
        ms.sort_by(f64::total_cmp);
        let at = |p: usize| ms[ms.len() * p / 100];
        println!("PRESENT {what}: median {:.3} ms, p90 {:.3}, most {:.3} ({} times)", at(50), at(90), ms[ms.len() - 1], ms.len());
    }

    /// Copies `from` into the surface; how long its lock, the copy and its unlock took, and
    /// how many pages the system had to bring in meanwhile.
    unsafe fn rewrite(s: Id, from: &[u8], stride: usize, how: How) -> [f64; 4] {
        #[link(name = "IOSurface", kind = "framework")]
        extern "C" {
            fn IOSurfaceLock(surface: Id, options: u32, seed: *mut u32) -> i32;
            fn IOSurfaceUnlock(surface: Id, options: u32, seed: *mut u32) -> i32;
            fn IOSurfaceGetBaseAddress(surface: Id) -> *mut u8;
            fn IOSurfaceGetBytesPerRow(surface: Id) -> usize;
        }
        let How { options, threads, again, locked } = how;
        let ms = |t: Instant| t.elapsed().as_secs_f64() * 1e3;
        let faults = || {
            let mut r: libc::rusage = std::mem::zeroed();
            libc::getrusage(libc::RUSAGE_SELF, &mut r);
            r.ru_minflt as f64
        };
        let (t, before) = (Instant::now(), faults());
        if !locked {
            assert_eq!(IOSurfaceLock(s, options, null_mut()), 0);
        }
        let lock = ms(t);
        let (to, to_stride) = (IOSurfaceGetBaseAddress(s) as usize, IOSurfaceGetBytesPerRow(s));
        let rows = from.len() / stride;
        let copy = || {
            let t = Instant::now();
            crate::render::in_rows(rows, threads, &|y| {
                std::ptr::copy_nonoverlapping(from.as_ptr().add(y * stride), (to + y * to_stride) as *mut u8, stride);
            });
            ms(t)
        };
        let mut took = copy();
        let brought = faults() - before;
        if again {
            took = copy();
        }
        let t = Instant::now();
        if !locked {
            IOSurfaceUnlock(s, options, null_mut());
        }
        [lock, took, ms(t), brought]
    }

    /// Writes one byte to each of its pages, the one that is there.
    unsafe fn touch(s: Id) {
        #[link(name = "IOSurface", kind = "framework")]
        extern "C" {
            fn IOSurfaceLock(surface: Id, options: u32, seed: *mut u32) -> i32;
            fn IOSurfaceUnlock(surface: Id, options: u32, seed: *mut u32) -> i32;
            fn IOSurfaceGetBaseAddress(surface: Id) -> *mut u8;
            fn IOSurfaceGetAllocSize(surface: Id) -> usize;
        }
        IOSurfaceLock(s, 0, null_mut());
        let at = IOSurfaceGetBaseAddress(s);
        for i in (0..IOSurfaceGetAllocSize(s)).step_by(4096) {
            at.add(i).write_volatile(at.add(i).read_volatile());
        }
        IOSurfaceUnlock(s, 0, null_mut());
    }

    #[derive(Clone, Copy)]
    struct How {
        options: u32,
        threads: usize,
        /// Copied twice, the second time counts.
        again: bool,
        /// It is locked already, and stays so.
        locked: bool,
    }

    /// Each step of a `present` by itself, and one thing at a time done otherwise: what
    /// is it that takes ten times as long as the copy?
    unsafe fn steps(layer: &Layer) {
        use crate::mac_present::Surface;
        #[derive(Clone, Copy, PartialEq)]
        enum Write {
            /// As the program does.
            Ours,
            /// As it did: one pixel after the other.
            ByPixel,
            /// The system's own copy.
            Plain,
            /// A byte of each page.
            Touch,
            Nothing,
        }
        let (w, h) = (1920, 1080);
        let mut b = BackBuffer::new(w, h).unwrap();
        let whole = Rect { x: 0, y: 0, w, h };
        let small = Rect { x: 611, y: 333, w: 90, h: 24 };
        let plain = How { options: 0, threads: 1, again: false, locked: false };
        let l = layer.layer.id() as usize;
        let ms = |t: Instant| t.elapsed().as_secs_f64() * 1e3;
        // How long: contents given, committed.
        let show = move |s: usize| {
            let (transaction, t) = (class(c"CATransaction"), Instant::now());
            send!(transaction, c"begin"; ());
            send!(l as Id, c"setContents:", s as Id => Id; ());
            let given = ms(t);
            let t = Instant::now();
            send!(transaction, c"commit"; ());
            [given, ms(t)]
        };
        for (what, write, part, colours, pause, elsewhere) in [
            ("as the program does", Write::Ours, whole, true, 0.012, false),
            ("the same colours each time", Write::Ours, whole, false, 0.012, false),
            ("pixel by pixel", Write::ByPixel, whole, true, 0.012, false),
            ("the system's copy", Write::Plain, whole, true, 0.012, false),
            ("the system's copy, the same colours", Write::Plain, whole, false, 0.012, false),
            ("a byte of each page", Write::Touch, whole, true, 0.012, false),
            ("nothing written, the other surface shown", Write::Nothing, whole, true, 0.012, false),
            ("100 ms apart", Write::Ours, whole, true, 0.1, false),
            ("committed on another thread", Write::Ours, whole, true, 0.012, true),
            ("a small part", Write::Ours, small, true, 0.012, false),
        ] {
            let mut two = [Surface::new(w, h).unwrap(), Surface::new(w, h).unwrap()];
            let mut n = 0u8;
            let mut all = Vec::new();
            for i in 0..46 {
                n = n.wrapping_add(3);
                b.fill(part, if colours { [n, 90, 200 - n / 2] } else { [9, 90, 200] });
                let s = &mut two[i % 2];
                let whole_time = Instant::now();
                let pool = Pool::new();
                let t = Instant::now();
                match write {
                    Write::Ours => {
                        s.stale = vec![if i < 2 { whole } else { part }];
                        assert!(s.write(&b, &[]));
                    }
                    Write::Plain => {
                        rewrite(s.id(), b.bytes(), w as usize * 4, plain);
                    }
                    Write::ByPixel => {
                        #[link(name = "IOSurface", kind = "framework")]
                        extern "C" {
                            fn IOSurfaceLock(surface: Id, options: u32, seed: *mut u32) -> i32;
                            fn IOSurfaceUnlock(surface: Id, options: u32, seed: *mut u32) -> i32;
                            fn IOSurfaceGetBaseAddress(surface: Id) -> *mut u8;
                        }
                        IOSurfaceLock(s.id(), 0, null_mut());
                        let to = std::slice::from_raw_parts_mut(IOSurfaceGetBaseAddress(s.id()), b.bytes().len());
                        for (to, from) in to.chunks_exact_mut(4).zip(b.bytes().chunks_exact(4)) {
                            let px = u32::from_le_bytes([from[0], from[1], from[2], from[3]]) | 0xff00_0000;
                            to.copy_from_slice(&px.to_le_bytes());
                        }
                        IOSurfaceUnlock(s.id(), 0, null_mut());
                    }
                    Write::Touch => touch(s.id()),
                    Write::Nothing => (),
                }
                let written = ms(t);
                let id = s.id() as usize;
                let [given, committed] = if elsewhere {
                    std::thread::spawn(move || {
                        let _pool = Pool::new();
                        show(id)
                    })
                    .join()
                    .unwrap()
                } else {
                    show(id)
                };
                let t = Instant::now();
                drop(pool);
                let gone = ms(t);
                let took = [written, given, committed, gone, ms(whole_time)];
                wait(pause);
                if i >= 6 {
                    all.push(took);
                }
            }
            let of = |i: usize| {
                let mut v: Vec<f64> = all.iter().map(|a| a[i]).collect();
                v.sort_by(f64::total_cmp);
                v[v.len() / 2]
            };
            println!("STEPS {what}: written {:.3} ms, given {:.3}, committed {:.3}, let go {:.3}; in all {:.3}", of(0), of(1), of(2), of(3), of(4));
        }
    }

    /// The ways to bring 1920 x 1080 changed pixels into the surface, in turns within one loop,
    /// so that whatever else the machine does meets all of them; each by one thread and by as many
    /// as the viewer takes.
    unsafe fn ways(layer: &Layer) {
        use crate::mac_present::{opaque, Surface};
        #[link(name = "IOSurface", kind = "framework")]
        extern "C" {
            fn IOSurfaceLock(surface: Id, options: u32, seed: *mut u32) -> i32;
            fn IOSurfaceUnlock(surface: Id, options: u32, seed: *mut u32) -> i32;
            fn IOSurfaceGetBaseAddress(surface: Id) -> *mut u8;
            fn IOSurfaceGetBytesPerRow(surface: Id) -> usize;
        }
        fn plain(from: &[u8], to: &mut [u8]) {
            to.copy_from_slice(from);
        }
        #[cfg(target_arch = "x86_64")]
        fn past(from: &[u8], to: &mut [u8]) {
            use std::arch::x86_64::*;
            let head = to.as_ptr().align_offset(16).min(to.len());
            let body = head + (to.len() - head) / 16 * 16;
            opaque(&from[..head], &mut to[..head]);
            // SAFETY: SSE2 is in every x86-64; 16 bytes at a time within both, `to` aligned.
            unsafe {
                let four = _mm_set1_epi32(0xff00_0000u32 as i32);
                for i in (head..body).step_by(16) {
                    let px = _mm_or_si128(_mm_loadu_si128(from.as_ptr().add(i).cast()), four);
                    _mm_stream_si128(to.as_mut_ptr().add(i).cast(), px);
                }
                _mm_sfence();
            }
            opaque(&from[body..], &mut to[body..]);
        }
        #[cfg(target_arch = "x86_64")]
        #[target_feature(enable = "avx2")]
        fn wide(from: &[u8], to: &mut [u8]) {
            use std::arch::x86_64::*;
            let body = to.len() / 32 * 32;
            // SAFETY: 32 bytes at a time within both.
            unsafe {
                let four = _mm256_set1_epi32(0xff00_0000u32 as i32);
                for i in (0..body).step_by(32) {
                    let px = _mm256_or_si256(_mm256_loadu_si256(from.as_ptr().add(i).cast()), four);
                    _mm256_storeu_si256(to.as_mut_ptr().add(i).cast(), px);
                }
            }
            opaque(&from[body..], &mut to[body..]);
        }
        type Row = fn(&[u8], &mut [u8]);
        let (w, h) = (1920i32, 1080i32);
        let rule = dfv_engine::work::workers_for(h as usize, dfv_engine::work::DRAW_ROWS);
        let mut all: Vec<(&str, usize, Row)> = Vec::new();
        for threads in [1, rule] {
            all.push(("as the program does", threads, opaque));
            all.push(("the system's copy", threads, plain));
            #[cfg(target_arch = "x86_64")]
            {
                all.push(("past the cache", threads, past));
                if std::is_x86_feature_detected!("avx2") {
                    // SAFETY: just looked.
                    all.push(("32 bytes at a time", threads, |from, to| unsafe { wide(from, to) }));
                }
            }
        }
        let mut b = BackBuffer::new(w, h).unwrap();
        let two = [Surface::new(w, h).unwrap(), Surface::new(w, h).unwrap()];
        let ms = |t: Instant| t.elapsed().as_secs_f64() * 1e3;
        let mut took = vec![Vec::new(); all.len()];
        let mut n = 0u8;
        for _ in 0..12 {
            for (i, (_, threads, row)) in all.iter().enumerate() {
                for k in 0..8 {
                    n = n.wrapping_add(3);
                    b.fill(Rect { x: 0, y: 0, w, h }, [n, 90, 200 - n / 2]);
                    let _pool = Pool::new();
                    let (s, from, len) = (two[k % 2].id(), b.bytes(), w as usize * 4);
                    let t = Instant::now();
                    assert_eq!(IOSurfaceLock(s, 0, null_mut()), 0);
                    let (at, stride) = (IOSurfaceGetBaseAddress(s) as usize, IOSurfaceGetBytesPerRow(s));
                    crate::render::in_rows(h as usize, *threads, &|y| {
                        row(&from[y * len..][..len], std::slice::from_raw_parts_mut((at + y * stride) as *mut u8, len));
                    });
                    IOSurfaceUnlock(s, 0, null_mut());
                    let written = ms(t);
                    send!(class(c"CATransaction"), c"begin"; ());
                    send!(layer.layer.id(), c"setContents:", s => Id; ());
                    send!(class(c"CATransaction"), c"commit"; ());
                    // (The first two follow another way's.)
                    if k >= 2 {
                        took[i].push([written, ms(t)]);
                    }
                    wait(0.012);
                }
            }
        }
        for ((what, threads, _), took) in all.iter().zip(&took) {
            let of = |i: usize, p: usize| {
                let mut v: Vec<f64> = took.iter().map(|t| t[i]).collect();
                v.sort_by(f64::total_cmp);
                v[v.len() * p / 100]
            };
            println!("WAYS {what}, {threads} threads: written {:.3} ms (p10 {:.3}, p90 {:.3}); in all {:.3} (p90 {:.3})", of(0, 50), of(0, 10), of(0, 90), of(1, 50), of(1, 90));
        }
    }

    /// Of 1920 x 1080 pixels handed over: what takes how long.
    unsafe fn where_it_goes(layer: &Layer) {
        use crate::mac_present::Surface;
        const AVOID_SYNC: u32 = 2;
        let (w, h) = (1920, 1080);
        let from = vec![90u8; w * h * 4];
        let mut to = vec![1u8; from.len()];
        let tell = |what: &str, all: Vec<[f64; 4]>| {
            let of = |i: usize| {
                let mut v: Vec<f64> = all.iter().map(|a| a[i]).collect();
                v.sort_by(f64::total_cmp);
                (v[v.len() / 2], v[v.len() / 10], v[v.len() * 9 / 10])
            };
            let c = of(1);
            println!("COPY {what}: lock {:.3} ms, copy {:.3} (p10 {:.3}, p90 {:.3}), unlock {:.3}, pages brought in {}", of(0).0, c.0, c.1, c.2, of(2).0, of(3).0);
        };
        let mut plain = Vec::new();
        for _ in 0..40 {
            let t = Instant::now();
            to.copy_from_slice(std::hint::black_box(&from));
            std::hint::black_box(&mut to);
            plain.push([0.0, t.elapsed().as_secs_f64() * 1e3, 0.0, 0.0]);
        }
        tell("memory to memory", plain);
        let new = || Surface::new(w as i32, h as i32).unwrap();
        let s = new();
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        let rule = dfv_engine::work::workers_for(h, dfv_engine::work::DRAW_ROWS);
        println!("COPY on {cores} cores; the viewer's rule for drawing gives {rule} threads");
        let one = How { options: 0, threads: 1, again: false, locked: false };
        let all = How { threads: rule, ..one };
        for how in [one, How { threads: 2, ..one }, all] {
            tell(&format!("a surface never shown, {} threads", how.threads), (0..40).map(|_| rewrite(s.id(), &from, w * 4, how)).collect());
        }
        let show = |s: Id| {
            send!(class(c"CATransaction"), c"begin"; ());
            send!(layer.layer.id(), c"setContents:", s => Id; ());
            send!(class(c"CATransaction"), c"commit"; ());
        };
        for (what, surfaces, pause, how, touched) in [
            ("2 in turns, one thread", 2, 0.012, one, false),
            ("2 in turns, 2 threads", 2, 0.012, How { threads: 2, ..one }, false),
            ("2 in turns, all threads", 2, 0.012, all, false),
            ("2 in turns, all threads, 60 ms apart", 2, 0.06, all, false),
            ("2 in turns, one thread, 60 ms apart", 2, 0.06, one, false),
            ("2 in turns, all threads, 60 ms apart, touched before", 2, 0.06, all, true),
            ("2 in turns, all threads, not synchronised", 2, 0.012, How { options: AVOID_SYNC, ..all }, false),
            ("2 in turns, all threads, the copy again", 2, 0.012, How { again: true, ..all }, false),
            ("2 in turns, all threads, locked for good", 2, 0.012, How { locked: true, ..all }, false),
            ("2 in turns, all threads, locked for good, 60 ms apart", 2, 0.06, How { locked: true, ..all }, false),
            ("3 in turns, all threads", 3, 0.012, all, false),
            ("1, always shown, all threads", 1, 0.012, all, false),
        ] {
            let all: Vec<Surface> = (0..surfaces).map(|_| new()).collect();
            if how.locked {
                #[link(name = "IOSurface", kind = "framework")]
                extern "C" {
                    fn IOSurfaceLock(surface: Id, options: u32, seed: *mut u32) -> i32;
                }
                all.iter().for_each(|s| assert_eq!(IOSurfaceLock(s.id(), 0, null_mut()), 0));
            }
            let mut took = Vec::new();
            for i in 0..50 {
                let s = all[i % surfaces].id();
                let t = rewrite(s, &from, w * 4, how);
                show(s);
                wait(pause);
                if touched {
                    touch(all[(i + 1) % surfaces].id());
                }
                if i >= 6 {
                    took.push(t);
                }
            }
            tell(what, took);
        }
        // One that nobody shows any more: is it slow the first time alone?
        let (a, b) = (new(), new());
        for _ in 0..3 {
            for s in [&a, &b] {
                rewrite(s.id(), &from, w * 4, all);
                show(s.id());
                wait(0.05);
            }
        }
        println!("COPY one just taken off, five times in a row: {:?}", (0..5).map(|_| rewrite(a.id(), &from, w * 4, all).map(|v| (v * 1e3).round() / 1e3)).collect::<Vec<_>>());
    }

    /// The other road: a CGImage of a copy of the buffer each time.
    unsafe fn as_image(layer: Id, b: &BackBuffer, space: Id) {
        let _pool = Pool::new();
        let data = Owned::new(CFDataCreate(null_mut(), b.bytes().as_ptr(), b.bytes().len() as isize)).unwrap();
        let from = Owned::new(CGDataProviderCreateWithCFData(data.id())).unwrap();
        let (w, h) = (b.w as usize, b.h as usize);
        let image = Owned::new(CGImageCreate(w, h, 8, 32, b.stride(), space, BGRX, from.id(), null(), false, 0)).unwrap();
        send!(class(c"CATransaction"), c"begin"; ());
        send!(layer, c"setContents:", image.id() => Id; ());
        send!(class(c"CATransaction"), c"commit"; ());
    }

    unsafe fn how_long() {
        let (win, view) = window(1920.0, 1080.0);
        let scale = send!(win, c"backingScaleFactor"; f64);
        let dpi = (96.0 * scale) as u32;
        println!("SCREEN {scale} device px a point, dpi {dpi}");
        let (w, h) = ((1920.0 * scale) as i32, (1080.0 * scale) as i32);
        let mut layer = Layer::new(view).unwrap();
        let mut b = BackBuffer::new(w, h).unwrap();
        let whole = Rect { x: 0, y: 0, w, h };
        // (A part as large as the mark is given for, whatever the screen's scaling is.)
        let full = Rect { w: 1920, h: 1080, ..whole };
        let small = Rect { x: 611, y: 333, w: 90, h: 24 };
        let mut n = 0u8;
        let mut turn = |layer: &mut Layer, part: Rect| {
            n = n.wrapping_add(3);
            b.fill(part, [n, 90, 200 - n / 2]);
            let t = Instant::now();
            assert!(layer.present(&b, &[], &[part], dpi));
            let ms = t.elapsed().as_secs_f64() * 1e3;
            wait(0.012);
            ms
        };
        println!("PRESENT the very first, with its surface: {:.3} ms; the second: {:.3}", turn(&mut layer, whole), turn(&mut layer, whole));
        for round in 0..2 {
            told(&format!("1920 x 1080, round {round}"), (0..100).map(|_| turn(&mut layer, full)).collect());
            turn(&mut layer, small);
            told(&format!("90 x 24, round {round}"), (0..100).map(|_| turn(&mut layer, small)).collect());
            let after = |layer: &mut Layer, turn: &mut dyn FnMut(&mut Layer, Rect) -> f64| {
                turn(layer, full);
                turn(layer, small)
            };
            told(&format!("90 x 24 just after 1920 x 1080, round {round}"), (0..30).map(|_| after(&mut layer, &mut turn)).collect());
        }
        println!("SURFACES {} in turns", layer.surfaces.len());
        where_it_goes(&layer);
        steps(&layer);
        ways(&layer);
        // The other road, in the same layer.
        let space = srgb().unwrap();
        let mut b = BackBuffer::new(w, h).unwrap();
        let mut image = |part: Rect| {
            n = n.wrapping_add(3);
            b.fill(part, [n, 90, 200 - n / 2]);
            let t = Instant::now();
            as_image(layer.layer.id(), &b, space.id());
            let ms = t.elapsed().as_secs_f64() * 1e3;
            wait(0.012);
            ms
        };
        told("as a CGImage, 1920 x 1080", (0..60).map(|_| image(full)).collect());
        told("as a CGImage, 90 x 24", (0..60).map(|_| image(small)).collect());
        drop(layer);
        send!(win, c"close"; ());
        wait(0.1);
    }

    /// A chart in a window, and what the screen then has, by the system's own
    /// `screencapture`: turned back into sRGB, and compared. `bare`: with the buffer's own
    /// fourth bytes, which say "see through": does an opaque layer look at them?
    unsafe fn on_the_screen(folder: &Path, bare: bool) {
        let (win, view) = window(480.0, 300.0);
        let scale = send!(win, c"backingScaleFactor"; f64);
        let (w, h) = ((480.0 * scale) as i32, (300.0 * scale) as i32);
        let mut layer = Layer::new(view).unwrap();
        let mut b = BackBuffer::new(w, h).unwrap();
        // Tiles of 30 px: no edge of one is looked at.
        let colour = |x: i32, y: i32| [(x * 16) as u8, (y * 27) as u8, ((x * 5 + y * 3) % 9 * 31) as u8];
        for y in 0..h / 30 {
            for x in 0..w / 30 {
                b.fill(Rect { x: x * 30, y: y * 30, w: 30, h: 30 }, colour(x, y));
            }
        }
        assert!(layer.present(&b, &[], &[], (96.0 * scale) as u32));
        // By a part, at an odd place.
        let part = Rect { x: 35, y: 71, w: 17, h: 11 };
        b.fill(part, [255, 0, 0]);
        assert!(layer.present(&b, &[], &[part], (96.0 * scale) as u32));
        if bare {
            let s = layer.surfaces.iter().enumerate().find(|(i, _)| Some(*i) != layer.shown).unwrap().1.id();
            rewrite(s, b.bytes(), b.stride(), How { options: 0, threads: 1, again: false, locked: false });
            send!(layer.layer.id(), c"setContents:", s => Id; ());
            println!("SCREEN with nothing in the fourth byte:");
        }
        wait(1.0);
        let number = send!(win, c"windowNumber"; isize);
        let (taken, turned) = (folder.join("screen.png"), folder.join("screen_srgb.png"));
        let ok = Command::new("screencapture").args(["-x", "-o", &format!("-l{number}")]).arg(&taken).status();
        println!("SCREEN capture of window {number}: {ok:?}, {:?} bytes", std::fs::metadata(&taken).map(|m| m.len()));
        let ok = Command::new("sips").args(["-m", "/System/Library/ColorSync/Profiles/sRGB Profile.icc"]).arg(&taken).arg("--out").arg(&turned).output();
        println!("SCREEN turned into sRGB: {:?}", ok.map(|o| o.status));
        for file in [taken, turned] {
            let Ok(data) = std::fs::read(&file) else { continue };
            let Ok(head) = dfv_core::api::png_probe(&data) else { continue };
            let (pw, ph) = (head.width as usize, head.height as usize);
            let mut rgb = vec![0; pw * ph * 3];
            let stop = std::sync::atomic::AtomicI32::new(0);
            let got = dfv_core::api::png_decode(&data, &mut rgb, pw * 3, pw as u32, ph as u32, [0; 3], 1, 0, &stop, &mut |_, _| false);
            if got.is_err() || pw < w as usize || ph < h as usize {
                println!("SCREEN {}: {pw} x {ph}, can't be read", file.display());
                continue;
            }
            // The title bar is above.
            let top = ph - h as usize;
            let mut worst = Vec::new();
            for y in 0..h / 30 {
                for x in 0..w / 30 {
                    let at = ((top + (y * 30 + 22) as usize) * pw + (x * 30 + 22) as usize) * 3;
                    let (is, was) = (&rgb[at..at + 3], colour(x, y));
                    worst.push(((0..3).map(|i| is[i].abs_diff(was[i])).max().unwrap(), was, is.to_vec()));
                }
            }
            worst.sort();
            let n = worst.len();
            let red = ((top + 76) * pw + 43) * 3;
            println!("SCREEN {}: {pw} x {ph}; of {n} colours the middle one is {} off, the worst {:?}; the red part {:?}", file.display(), worst[n / 2].0, worst[n - 1], &rgb[red..red + 3]);
        }
        drop(layer);
        send!(win, c"close"; ());
    }

    unsafe fn menus(app: Id) {
        assert!(mac::start(hears), "AppKit is there");
        send!(app, c"finishLaunching"; ());
        let bar = send!(app, c"mainMenu"; Id);
        let told = |bar: Id| tell_menus(bar);
        told(bar);
        // Without an entry of ours in it: does AppKit put its own there?
        let other = mac::menu_bar(null_mut()).unwrap();
        let view = send!(send!(other.id(), c"itemAtIndex:", 2 => isize; Id), c"submenu"; Id);
        send!(view, c"removeItemAtIndex:", 0 => isize; ());
        send!(app, c"setMainMenu:", other.id() => Id; ());
        wait(0.2);
        println!("MENU of View, with nothing of ours in it:");
        told(other.id());
        send!(app, c"setMainMenu:", bar => Id; ());
        wait(0.2);
        works(app, bar);
    }

    unsafe fn tell_menus(bar: Id) {
        for i in 0..send!(bar, c"numberOfItems"; isize) {
            let menu = send!(send!(bar, c"itemAtIndex:", i => isize; Id), c"submenu"; Id);
            let mut all = Vec::new();
            for k in 0..send!(menu, c"numberOfItems"; isize) {
                let e = send!(menu, c"itemAtIndex:", k => isize; Id);
                let held = send!(e, c"keyEquivalentModifierMask"; usize) >> 16;
                let how = [(c"isHidden", "hidden"), (c"isAlternate", "alternate")];
                let how: Vec<&str> = how.iter().filter(|(s, _)| {
                    let f: unsafe extern "C" fn(Id, Id) -> bool = std::mem::transmute(crate::mac_sys::objc_msgSend as unsafe extern "C" fn());
                    f(e, crate::mac_sys::selector(s))
                }).map(|(_, n)| *n).collect();
                all.push(format!("{} [{} {held:x} {how:?}]", words(send!(e, c"title"; Id)), words(send!(e, c"keyEquivalent"; Id))));
            }
            println!("MENU {:?}: {}", words(send!(menu, c"title"; Id)), all.join(", "));
        }
    }

    unsafe fn works(app: Id, bar: Id) {
        // The keys, as AppKit hands them to the menu bar.
        const KEY_DOWN: usize = 10;
        const COMMAND: usize = 1 << 20;
        let press = |key: &str| {
            let s = string(key).unwrap();
            let zero = [0.0f64; 2];
            #[repr(C)]
            struct Point(f64, f64);
            let e = send!(class(c"NSEvent"), c"keyEventWithType:location:modifierFlags:timestamp:windowNumber:context:characters:charactersIgnoringModifiers:isARepeat:keyCode:",
                KEY_DOWN => usize, Point(zero[0], zero[1]) => Point, COMMAND => usize, 0.0 => f64, 0 => isize, null_mut() => Id, s.id() => Id, s.id() => Id, false => bool, 0 => u16; Id);
            send!(bar, c"performKeyEquivalent:", e => Id; bool)
        };
        assert!(press("o") && press("s"));
        assert_eq!(heard(), [Heard::Open, Heard::SaveAs]);
        // Quit is asked for, and this viewer says no.
        assert!(press("q"));
        assert_eq!(heard(), [Heard::Quit]);
        // Files from Finder, as AppKit tells its delegate.
        let names = ["/tmp/caf\u{e9} 1.jpg", "/tmp/\u{5d0} %20#?.png"];
        let urls = send!(class(c"NSMutableArray"), c"array"; Id);
        for n in names {
            let url = send!(class(c"NSURL"), c"fileURLWithPath:", string(n).unwrap().id() => Id; Id);
            send!(urls, c"addObject:", url => Id; ());
        }
        // (By its address, as Finder tells it: the name's own bytes, whichever way its accent is written.)
        let address = string("file:///tmp/caf%C3%A9%202.jpg").unwrap();
        let url = send!(class(c"NSURL"), c"URLWithString:", address.id() => Id; Id);
        send!(urls, c"addObject:", url => Id; ());
        let web = send!(class(c"NSURL"), c"URLWithString:", string("https://example.org/a.jpg").unwrap().id() => Id; Id);
        send!(urls, c"addObject:", web => Id; ());
        // A name that isn't UTF-8, and an address that names no file.
        let odd = b"/tmp/caf\xe9 3.jpg";
        let url = Owned::new(CFURLCreateFromFileSystemRepresentation(null_mut(), odd.as_ptr(), odd.len() as isize, 0)).unwrap();
        println!("FINDER {odd:?} has a path as text: {}", !send!(url.id(), c"path"; Id).is_null());
        send!(urls, c"addObject:", url.id() => Id; ());
        let nothing = send!(class(c"NSURL"), c"URLWithString:", string("file:").unwrap().id() => Id; Id);
        println!("FINDER an address that names nothing: there is one {}, of a file {}", !nothing.is_null(), send!(nothing, c"isFileURL"; bool));
        if !nothing.is_null() {
            send!(urls, c"addObject:", nothing => Id; ());
        }
        let delegate = send!(app, c"delegate"; Id);
        send!(delegate, c"application:openURLs:", app => Id, urls => Id; ());
        let [Heard::Files(files)] = &heard()[..] else { panic!("no files") };
        println!("FINDER {files:?}");
        assert_eq!(files.len(), 4);
        assert_eq!(files[3].as_os_str().as_bytes(), odd);
        assert!(files[2] == Path::new("/tmp/caf\u{e9} 2.jpg"), "{:?}", files[2]);
        assert!(files[1] == Path::new(names[1]) && files[0].to_string_lossy().ends_with(" 1.jpg"));
        println!("MENU works");
    }

    pub fn main() {
        let folder = PathBuf::from(std::env::args_os().nth(1).unwrap_or(".".into()));
        let _pool = Pool::new();
        // SAFETY: AppKit on the main thread, with its own classes.
        unsafe {
            let app = send!(class(c"NSApplication"), c"sharedApplication"; Id);
            send!(app, c"setActivationPolicy:", 0 => isize; bool);
            // (Each for itself: what one finds wrong mustn't hide what the next measures.)
            let parts: [&dyn Fn(); 3] = [&|| menus(app), &|| how_long(), &|| [false, true].into_iter().for_each(|bare| on_the_screen(&folder, bare))];
            let well = parts.map(|part| std::panic::catch_unwind(std::panic::AssertUnwindSafe(part)).is_ok());
            if well != [true; 3] {
                println!("FAULT in the menus, the times, the screen: {well:?}");
                std::process::exit(1);
            }
        }
    }
}
