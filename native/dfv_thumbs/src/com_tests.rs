//! The class as Windows uses it: asked for by COM's rules, given streams of this test's
//! own. Nothing is registered: the maker that is asked when ours fails is one of this process,
//! and the record that names it is in a registry file of this test's own, as in
//! tests/registry.rs. With DFV_THUMBS_DLL=<a built dfv_thumbs.dll> that one is loaded and tested.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows::core::{s, w, IUnknown, Interface, Ref, Result, BOOL, GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{E_NOTIMPL, S_FALSE, S_OK};
use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject, GetObjectW, DIBSECTION, HBITMAP};
use windows::Win32::System::Com::{
    CoInitializeEx, CoRegisterClassObject, CoRevokeClassObject, CoTaskMemAlloc, IClassFactory, IClassFactory_Impl, ISequentialStream_Impl, IStream,
    IStream_Impl, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, LOCKTYPE, REGCLS_MULTIPLEUSE, STATFLAG, STATSTG, STGC, STREAM_SEEK, STREAM_SEEK_SET,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithStream, IInitializeWithStream_Impl};
use windows::Win32::UI::Shell::{IThumbnailProvider, IThumbnailProvider_Impl, WTSAT_ARGB, WTSAT_RGB, WTS_ALPHATYPE};

const OURS: GUID = GUID::from_u128(0x409607bc_907d_4fb2_89cb_37adfffef8f7);
const THEIRS: GUID = GUID::from_u128(0xaaaaaaaa_0000_0000_0000_000000000001);

type CanUnload = extern "system" fn() -> HRESULT;
type GetClass = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;

/// What the DLL gives Windows.
fn dll() -> &'static (GetClass, CanUnload) {
    static DLL: OnceLock<(GetClass, CanUnload)> = OnceLock::new();
    DLL.get_or_init(|| {
        let Some(file) = std::env::var_os("DFV_THUMBS_DLL") else { return (crate::DllGetClassObject, crate::DllCanUnloadNow) };
        let wide: Vec<u16> = file.to_string_lossy().encode_utf16().chain(Some(0)).collect();
        unsafe {
            let module = LoadLibraryW(PCWSTR(wide.as_ptr())).unwrap();
            let of = |name| GetProcAddress(module, name).unwrap();
            (std::mem::transmute(of(s!("DllGetClassObject"))), std::mem::transmute(of(s!("DllCanUnloadNow"))))
        }
    })
}

fn class(of: GUID) -> Result<IClassFactory> {
    let mut made = std::ptr::null_mut();
    unsafe {
        dll().0(&of, &IClassFactory::IID, &mut made).ok()?;
        Ok(IClassFactory::from_raw(made))
    }
}

/// One at a time: some count what the process has.
fn begin() -> MutexGuard<'static, ()> {
    let alone = crate::picture::tests::alone();
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    alone
}

// ------------------------------------------------------------------------ a stream

#[derive(Default)]
struct File {
    name: &'static str,
    bytes: Vec<u8>,
    /// Said, if it isn't their number.
    size: Option<u64>,
    attributes: u32,
    /// Before every read.
    wait: Duration,
}

#[windows_core::implement(IStream)]
struct Stream {
    file: File,
    at: AtomicUsize,
    reads: &'static AtomicUsize,
}

#[allow(non_snake_case)]
impl ISequentialStream_Impl for Stream_Impl {
    fn Read(&self, into: *mut c_void, n: u32, read: *mut u32) -> HRESULT {
        self.reads.fetch_add(1, Ordering::Relaxed);
        std::thread::sleep(self.file.wait);
        let at = self.at.load(Ordering::Relaxed).min(self.file.bytes.len());
        let take = (n as usize).min(self.file.bytes.len() - at);
        unsafe {
            std::ptr::copy_nonoverlapping(self.file.bytes[at..].as_ptr(), into.cast(), take);
            if !read.is_null() {
                *read = take as u32;
            }
        }
        self.at.store(at + take, Ordering::Relaxed);
        if take < n as usize { S_FALSE } else { S_OK }
    }

    fn Write(&self, _: *const c_void, _: u32, _: *mut u32) -> HRESULT {
        panic!("the picture is written to")
    }
}

#[allow(non_snake_case)]
impl IStream_Impl for Stream_Impl {
    fn Seek(&self, to: i64, from: STREAM_SEEK, now: *mut u64) -> Result<()> {
        assert_eq!(from, STREAM_SEEK_SET);
        self.at.store(to as usize, Ordering::Relaxed);
        if !now.is_null() {
            unsafe { *now = to as u64 };
        }
        Ok(())
    }

    fn Stat(&self, stat: *mut STATSTG, _: &STATFLAG) -> Result<()> {
        let name: Vec<u16> = self.file.name.encode_utf16().chain(Some(0)).collect();
        unsafe {
            let text = CoTaskMemAlloc(name.len() * 2).cast::<u16>();
            std::ptr::copy_nonoverlapping(name.as_ptr(), text, name.len());
            let size = self.file.size.unwrap_or(self.file.bytes.len() as u64);
            *stat = STATSTG { pwcsName: PWSTR(text), cbSize: size, reserved: self.file.attributes, ..Default::default() };
        }
        Ok(())
    }

    fn SetSize(&self, _: u64) -> Result<()> {
        panic!("the picture is written to")
    }
    fn CopyTo(&self, _: Ref<IStream>, _: u64, _: *mut u64, _: *mut u64) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Commit(&self, _: &STGC) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Revert(&self) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Clone(&self) -> Result<IStream> {
        Err(E_NOTIMPL.into())
    }
}

static READS: AtomicUsize = AtomicUsize::new(0);

fn stream(file: File) -> IStream {
    READS.store(0, Ordering::Relaxed);
    Stream { file, at: AtomicUsize::new(0), reads: &READS }.into()
}

// ------------------------------------------------------------------------ pictures

/// What came back: its size, whether it has transparency, its rows (blue, green, red, opacity).
#[derive(Debug, PartialEq)]
struct Made {
    size: (i32, i32),
    clear: bool,
    bgra: Vec<u8>,
}

fn ask(file: File, side: u32) -> Result<Made> {
    unsafe {
        let maker: IInitializeWithStream = class(OURS)?.CreateInstance(None)?;
        maker.Initialize(&stream(file), 0)?;
        let (mut bitmap, mut alpha) = (HBITMAP::default(), WTS_ALPHATYPE::default());
        maker.cast::<IThumbnailProvider>()?.GetThumbnail(side, &mut bitmap, &mut alpha)?;
        let mut dib = DIBSECTION::default();
        assert_eq!(GetObjectW(bitmap.into(), size_of::<DIBSECTION>() as i32, Some((&raw mut dib).cast())), size_of::<DIBSECTION>() as i32, "no DIB");
        let (w, h) = (dib.dsBm.bmWidth, dib.dsBm.bmHeight);
        assert!(dib.dsBm.bmBitsPixel == 32 && dib.dsBmih.biCompression == 0, "the form of it");
        assert!(alpha == WTSAT_RGB || alpha == WTSAT_ARGB);
        let bgra = std::slice::from_raw_parts(dib.dsBm.bmBits.cast::<u8>(), (w * h * 4) as usize).to_vec();
        assert!(DeleteObject(bitmap.into()).as_bool());
        Ok(Made { size: (w, h), clear: alpha == WTSAT_ARGB, bgra })
    }
}

fn ppm(w: usize, h: usize) -> Vec<u8> {
    let mut file = format!("P6\n{w} {h}\n255\n").into_bytes();
    file.extend((0..w * h).flat_map(|i| [(i % w * 255 / w) as u8, (i / w * 255 / h) as u8, 90]));
    file
}

/// 32 bits, from the top down; its opacity rises from left to right.
fn tga(w: u8, h: u8) -> Vec<u8> {
    let mut file = vec![0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, w, 0, h, 0, 32, 0x28];
    file.extend((0..h).flat_map(|_| (0..w).flat_map(move |x| [10, 20, 200, (u32::from(x) * 255 / u32::from(w - 1)) as u8])));
    file
}

/// A TIFF whose rows are red, green, blue and white from the top, and which says how it is to be turned.
fn tiff(w: u16, h: u16, turned: u16) -> Vec<u8> {
    let tags: [(u16, u16, u32, u32); 10] = [
        (256, 3, 1, w.into()), (257, 3, 1, h.into()), (258, 3, 3, 134), (259, 3, 1, 1), (262, 3, 1, 2), (273, 4, 1, 140), (274, 3, 1, turned.into()),
        (277, 3, 1, 3), (278, 3, 1, h.into()), (279, 4, 1, u32::from(w) * u32::from(h) * 3),
    ];
    let mut file = b"II*\0\x08\0\0\0\x0a\0".to_vec();
    for (tag, kind, n, value) in tags {
        file.extend([tag.to_le_bytes(), kind.to_le_bytes()].concat());
        file.extend([n.to_le_bytes(), value.to_le_bytes()].concat());
    }
    file.extend([0; 4]);
    file.extend([8, 0, 8, 0, 8, 0]);
    assert_eq!(file.len(), 140);
    const ROWS: [[u8; 3]; 4] = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 255]];
    file.extend((0..h).flat_map(|y| ROWS[usize::from(y * 4 / h)].repeat(w.into())));
    file
}

fn failed(made: Result<Made>) -> HRESULT {
    made.map(|m| m.size).unwrap_err().code()
}

const E_FAILED: HRESULT = HRESULT(0x8004_B200_u32 as i32);

// --------------------------------------------------------------------------- tests

#[test]
fn com_s_rules() {
    let _alone = begin();
    assert_eq!(class(THEIRS).unwrap_err().code(), HRESULT(0x8004_0111_u32 as i32));
    let factory = class(OURS).unwrap();
    unsafe {
        assert_eq!(dll().1(), S_FALSE);
        let outer: IUnknown = factory.cast().unwrap();
        assert_eq!(factory.CreateInstance::<_, IUnknown>(&outer).unwrap_err().code(), HRESULT(0x8004_0110_u32 as i32));
        // Nobody but the thread that made it is to be let at it (it isn't agile).
        let one: IThumbnailProvider = factory.CreateInstance(None).unwrap();
        const AGILE: GUID = GUID::from_u128(0x94ea2b94_e9cc_49e0_c0ff_ee64ca8f5b90);
        let mut agile = std::ptr::null_mut();
        assert!(one.query(&AGILE, &mut agile).is_err() && agile.is_null());
        let (mut bitmap, mut alpha) = (HBITMAP::default(), WTS_ALPHATYPE::default());
        assert!(one.GetThumbnail(96, &mut bitmap, &mut alpha).is_err() && bitmap.is_invalid(), "without a stream");
        let begin: IInitializeWithStream = one.cast().unwrap();
        assert!(begin.Initialize(None, 0).is_err());
        let file = || stream(File { name: "a.ppm", bytes: ppm(60, 40), ..Default::default() });
        begin.Initialize(&file(), 0).unwrap();
        assert_eq!(begin.Initialize(&file(), 0).unwrap_err().code(), HRESULT(0x8007_04DF_u32 as i32));
        assert!(one.GetThumbnail(0, &mut bitmap, &mut alpha).is_err());
        assert!(one.GetThumbnail(96, std::ptr::null_mut(), &mut alpha).is_err());
        one.GetThumbnail(96, &mut bitmap, &mut alpha).unwrap();
        let _ = DeleteObject(bitmap.into());
    }
}

#[test]
fn what_it_looks_like() {
    let _alone = begin();
    let made = ask(File { name: "A PICTURE.PPM", bytes: ppm(600, 400), ..Default::default() }, 256).unwrap();
    assert_eq!((made.size, made.clear), ((256, 171), false));
    let at = |m: &Made, x: i32, y: i32| <[u8; 4]>::try_from(&m.bgra[((y * m.size.0 + x) * 4) as usize..][..4]).unwrap();
    let near = |a: [u8; 4], b: [u8; 4]| a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 4);
    assert!(near(at(&made, 255, 0), [90, 0, 254, 255]) && near(at(&made, 0, 170), [90, 254, 0, 255]), "{:?}", at(&made, 255, 0));
    // Never larger than it is.
    assert_eq!(ask(File { name: "a.ppm", bytes: ppm(30, 20), ..Default::default() }, 256).unwrap().size, (30, 20));
    // Transparency, its colours as they were.
    let clear = ask(File { name: "a.tga", bytes: tga(64, 32), ..Default::default() }, 96).unwrap();
    assert_eq!((clear.size, clear.clear), ((64, 32), true));
    assert!(near(at(&clear, 63, 5), [10, 20, 200, 255]) && near(at(&clear, 32, 5), [10, 20, 200, 129]), "{:?}", at(&clear, 32, 5));
    // Turned as the camera says: 6 has its first row at the right, 8 at the left, 3 is upside down.
    for (turned, size, red) in [(1, (80, 40), (40, 2)), (3, (80, 40), (40, 37)), (6, (40, 80), (37, 40)), (8, (40, 80), (2, 40))] {
        let made = ask(File { name: "a.tif", bytes: tiff(80, 40, turned), ..Default::default() }, 96).unwrap();
        assert_eq!(made.size, size, "{turned}");
        assert!(near(at(&made, red.0, red.1), [0, 0, 255, 255]), "{turned}: {:?}", at(&made, red.0, red.1));
    }
}

/// An error and never an end, and the next one works.
#[test]
fn files_that_are_none() {
    let _alone = begin();
    let whole = tiff(80, 40, 1);
    let noise: Vec<u8> = (0..200_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    let mut huge = format!("P6\n{0} {0}\n255\n", 2_000_000_000u32).into_bytes();
    huge.extend([7; 1000]);
    for ext in ["tif", "jpg", "png", "psd", "exr", "fits", "jp2", "webp", "heic", "avif", "jxl", "svg", "pdf", "cr2", "dds", "gif", "tga", "dcm", "hdr", "xcf"] {
        let name: &str = Box::leak(format!("a.{ext}").into_boxed_str());
        for bytes in [vec![], vec![0], noise.clone(), huge.clone()] {
            let (n, began) = (bytes.len(), Instant::now());
            // (A drawing of noise, and the first rows of a TGA, may be pictures to their readers.)
            if let Err(e) = ask(File { name, bytes, ..Default::default() }, 96) {
                assert!(e.code() == E_FAILED || e.code().0 == 0x8007_000E_u32 as i32, "{name}, {n} bytes: {e}");
            }
            assert!(began.elapsed() < Duration::from_secs(12), "{name}, {n} bytes");
        }
        // (Cut off anywhere: a part of it, or an error.)
        for n in [9, 100, 139, 200] {
            let _ = ask(File { name, bytes: whole[..n].to_vec(), ..Default::default() }, 96);
        }
    }
    for name in ["", "a", "a.", "a.nothing", "a.exe"] {
        assert_eq!(failed(ask(File { name, bytes: noise.clone(), ..Default::default() }, 96)), E_FAILED, "{name}");
    }
    assert!(ask(File { name: "a.tif", bytes: whole, ..Default::default() }, 96).is_ok());
}

/// A file that is online only is not read at all: that would fetch it.
#[test]
fn online_only() {
    let _alone = begin();
    for attributes in [0x1000, 0x4_0000, 0x40_0020] {
        let made = ask(File { name: "a.ppm", bytes: ppm(60, 40), attributes, ..Default::default() }, 96);
        assert_eq!((failed(made), READS.load(Ordering::Relaxed)), (HRESULT(0x8007_0005_u32 as i32), 0), "{attributes:#x}");
    }
    assert!(ask(File { name: "a.ppm", bytes: ppm(60, 40), attributes: 0x20, ..Default::default() }, 96).is_ok());
}

/// A stream that is as slow as it likes: ten seconds, then the next one's turn.
#[test]
fn a_slow_stream() {
    let _alone = begin();
    let began = Instant::now();
    let made = ask(File { name: "a.ppm", bytes: ppm(4000, 4000), wait: Duration::from_millis(900), ..Default::default() }, 96);
    assert_eq!(failed(made), E_FAILED);
    assert!((9..13).contains(&began.elapsed().as_secs()), "{:?}", began.elapsed());
    assert!(ask(File { name: "a.ppm", bytes: ppm(60, 40), ..Default::default() }, 96).is_ok());
}

#[link(name = "psapi")]
unsafe extern "system" {
    fn GetProcessMemoryInfo(process: isize, to: *mut [usize; 10], n: u32) -> i32;
}

/// Bytes that are this process's alone.
fn private() -> usize {
    let mut counters = [0usize; 10];
    assert_ne!(unsafe { GetProcessMemoryInfo(-1, &mut counters, 80) }, 0);
    counters[9]
}

/// Its memory and its files don't grow: the host is asked for a folder's pictures in one go.
#[test]
fn two_hundred_in_a_row() {
    let _alone = begin();
    let folder = std::env::temp_dir().join("Deep Field Viewer thumbnails");
    let ours = || {
        let id = format!("{}-", std::process::id());
        std::fs::read_dir(&folder).into_iter().flatten().flatten().filter(|f| f.file_name().to_string_lossy().starts_with(&id)).count()
    };
    let one = |i: usize| {
        let (name, bytes) = match i % 4 {
            0 => ("a.ppm", ppm(1500, 1000)),
            1 => ("a.tga", tga(200, 100)),
            2 => ("a.tif", tiff(800, 600, 6)),
            _ => ("a.psd", vec![1; 5000]),
        };
        assert_eq!(ask(File { name, bytes, ..Default::default() }, 256).is_ok(), i % 4 != 3);
    };
    (0..40).for_each(one);
    let before = private();
    (0..200).for_each(one);
    let grown = private().saturating_sub(before);
    assert!(grown < 16 << 20, "{grown} bytes more");
    assert_eq!(ours(), 0);
}

// ----------------------------------------------------------------- who was there before

static ASKED: AtomicU32 = AtomicU32::new(0);

/// Another program's maker: a bitmap as wide as it is asked for, one high. It reads the stream, as all do.
#[windows_core::implement(IInitializeWithStream, IThumbnailProvider, Agile = false)]
#[derive(Default)]
struct Theirs(AtomicUsize);

#[allow(non_snake_case)]
impl IInitializeWithStream_Impl for Theirs_Impl {
    fn Initialize(&self, stream: Ref<IStream>, _: u32) -> Result<()> {
        let (mut head, mut n) = ([0u8; 4], 0);
        unsafe { stream.ok()?.Read(head.as_mut_ptr().cast(), 4, Some(&mut n)).ok()? };
        assert_eq!((n, &head), (4, b"what"), "from its beginning");
        self.0.store(1, Ordering::Relaxed);
        Ok(())
    }
}

#[allow(non_snake_case)]
impl IThumbnailProvider_Impl for Theirs_Impl {
    fn GetThumbnail(&self, side: u32, bitmap: *mut HBITMAP, alpha: *mut WTS_ALPHATYPE) -> Result<()> {
        assert_eq!(self.0.load(Ordering::Relaxed), 1);
        ASKED.fetch_add(1, Ordering::Relaxed);
        unsafe {
            *bitmap = CreateBitmap(side as i32, 1, 1, 32, None);
            *alpha = WTSAT_ARGB;
        }
        Ok(())
    }
}

#[windows_core::implement(IClassFactory)]
struct TheirClass;

#[allow(non_snake_case)]
impl IClassFactory_Impl for TheirClass_Impl {
    fn CreateInstance(&self, _: Ref<IUnknown>, interface: *const GUID, object: *mut *mut c_void) -> Result<()> {
        let made: IUnknown = Theirs::default().into();
        unsafe { made.query(interface, object).ok() }
    }
    fn LockServer(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn RegLoadAppKeyW(file: PCWSTR, key: *mut usize, access: u32, options: u32, _: u32) -> u32;
    fn RegOverridePredefKey(root: usize, new: usize) -> u32;
    fn RegCreateKeyExW(key: usize, path: PCWSTR, _: u32, _: PCWSTR, _: u32, access: u32, _: *const c_void, made: *mut usize, _: *mut u32) -> u32;
    fn RegSetValueExW(key: usize, name: PCWSTR, _: u32, kind: u32, data: *const u8, n: u32) -> u32;
    fn RegCloseKey(key: usize) -> u32;
}

/// What ours can't make is made by the one the record names; never by ours again, and not for
/// a file that is online only.
#[test]
fn passed_on() {
    let _alone = begin();
    const USER: usize = 0x8000_0001_u32 as i32 as isize as usize;
    let file = std::env::temp_dir().join(format!("dfv-w15-com-{}.hive", std::process::id()));
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() };
    let (mut hive, path) = (0, wide(&file.to_string_lossy()));
    unsafe {
        assert_eq!(RegLoadAppKeyW(PCWSTR(path.as_ptr()), &mut hive, 0xF_003F, 0, 0), 0);
        assert_eq!(RegOverridePredefKey(USER, hive), 0);
    }
    let set = |path: &str, name: PCWSTR, value: &str| unsafe {
        let (mut key, path, value) = (0, wide(path), wide(value));
        assert_eq!(RegCreateKeyExW(hive, PCWSTR(path.as_ptr()), 0, PCWSTR::null(), 0, 0xF_003F, std::ptr::null(), &mut key, std::ptr::null_mut()), 0);
        assert_eq!(RegSetValueExW(key, name, 0, 1, value.as_ptr().cast(), value.len() as u32 * 2), 0);
        key
    };
    let record = |ext: &str, class: &str| unsafe { RegCloseKey(set(&format!(r"Software\DeepFieldViewer.Thumbnails\{ext}"), w!("Before"), class)) };
    record(".psd", &format!("{{{THEIRS:?}}}"));
    record(".exr", &format!("{{{OURS:?}}}"));
    record(".hdr", "no class");
    record(".xcf", "{11111111-2222-3333-4444-555555555555}");
    // (A type that isn't ours, of a program whose key we have for another.)
    record("Their.Program", &format!("{{{THEIRS:?}}}"));
    unsafe { RegCloseKey(set(r"Software\Classes\.other", w!(""), "Their.Program")) };
    let classes = set(r"Software\Classes\Their.Program", w!(""), "Theirs");
    let factory: IClassFactory = TheirClass.into();
    let token = unsafe { CoRegisterClassObject(&THEIRS, &factory, CLSCTX_INPROC_SERVER, REGCLS_MULTIPLEUSE) }.unwrap();

    let asked = |name: &'static str, attributes: u32| unsafe {
        let maker: IInitializeWithStream = class(OURS).unwrap().CreateInstance(None).unwrap();
        maker.Initialize(&stream(File { name, bytes: b"what is no picture at all".repeat(20), attributes, ..Default::default() }), 0).unwrap();
        let (mut bitmap, mut alpha) = (HBITMAP::default(), WTS_ALPHATYPE::default());
        let made = maker.cast::<IThumbnailProvider>().unwrap().GetThumbnail(77, &mut bitmap, &mut alpha);
        let _ = DeleteObject(bitmap.into());
        (made.map(|_| alpha).map_err(|e| e.code()), ASKED.swap(0, Ordering::Relaxed))
    };
    let (theirs, none) = (asked("a.PSD", 0), (Err(E_FAILED), 0));
    let others = ["a.exr", "a.hdr", "a.xcf", "a.tga"].map(|name| asked(name, 0));
    let away = asked("a.psd", 0x1000);
    const ROOT: usize = 0x8000_0000_u32 as i32 as isize as usize;
    let shared = unsafe {
        let mut all = 0;
        let path = wide(r"Software\Classes");
        RegCreateKeyExW(hive, PCWSTR(path.as_ptr()), 0, PCWSTR::null(), 0, 0xF_003F, std::ptr::null(), &mut all, std::ptr::null_mut());
        assert_eq!(RegOverridePredefKey(ROOT, all), 0);
        let made = asked("a.other", 0);
        RegOverridePredefKey(ROOT, 0);
        RegCloseKey(all);
        RegCloseKey(classes);
        made
    };
    unsafe {
        CoRevokeClassObject(token).unwrap();
        RegOverridePredefKey(USER, 0);
        RegCloseKey(hive);
    }
    for end in ["", ".LOG1", ".LOG2"] {
        let _ = std::fs::remove_file(format!("{}{end}", file.display()));
    }
    assert_eq!(theirs, (Ok(WTSAT_ARGB), 1));
    assert_eq!(others, [none; 4]);
    assert_eq!(shared, theirs);
    assert_eq!(away.1, 0);
}
