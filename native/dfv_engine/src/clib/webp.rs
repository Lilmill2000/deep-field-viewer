//! libwebp 1.6.0, for its encoder (WebP export, PHASE5_DESIGN 5.1; reading
//! stays with the vendored image-webp). Declarations from `webp/encode.h`;
//! BSD-3-Clause with a patent grant.

use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicPtr, Ordering};

/// `WebPPicture`, only pointed at.
#[repr(C)]
pub struct Picture {
    _private: [u8; 0],
}

/// `VP8_ENC_ERROR_OUT_OF_MEMORY` and `VP8_ENC_ERROR_BITSTREAM_OUT_OF_MEMORY`.
pub const ERROR_MEMORY: [c_int; 2] = [1, 2];

type CpuInfo = unsafe extern "C" fn(feature: c_int) -> c_int;

extern "C" {
    /// 0xMMmmrr.
    pub fn WebPGetEncoderVersion() -> c_int;
    /// Encodes 8-bit RGBA without loss into a buffer it makes (`WebPFree` it);
    /// returns the size, 0 on failure.
    pub fn WebPEncodeLosslessRGBA(rgba: *const u8, width: c_int, height: c_int, stride: c_int, output: *mut *mut u8) -> usize;
    pub fn WebPFree(ptr: *mut c_void);

    // The encoder on several threads, and its memory: `third_party/shim/webp_shim.c` and `mem.h` say what each does.
    pub fn dfv_webp_set_room(room: Option<extern "C" fn(usize) -> bool>);
    pub fn dfv_webp_malloc(size: usize) -> *mut c_void;
    pub fn dfv_webp_free(ptr: *mut c_void);
    pub fn dfv_webp_yuv(
        rgb: *const u8,
        step: c_int,
        stride: usize,
        w: c_int,
        rows: c_int,
        y: *mut u8,
        u: *mut u8,
        v: *mut u8,
        y_stride: c_int,
        uv_stride: c_int,
    ) -> c_int;
    pub fn dfv_webp_open(
        w: c_int,
        h: c_int,
        quality: f32,
        method: c_int,
        y: *mut u8,
        u: *mut u8,
        v: *mut u8,
        y_stride: c_int,
        uv_stride: c_int,
        levels: *mut i16,
        workers: c_int,
        error: *mut c_int,
    ) -> *mut c_void;
    pub fn dfv_webp_close(s: *mut c_void);
    pub fn dfv_webp_analyse(s: *mut c_void, worker: c_int, row: c_int);
    pub fn dfv_webp_segments(s: *mut c_void);
    pub fn dfv_webp_choose(s: *mut c_void, worker: c_int, row: c_int, x0: c_int, x1: c_int);
    pub fn dfv_webp_count(s: *mut c_void, worker: c_int, row: c_int) -> c_int;
    pub fn dfv_webp_tally(s: *mut c_void, row: c_int);
    pub fn dfv_webp_settle(s: *mut c_void);
    pub fn dfv_webp_head(s: *mut c_void, head: *mut *const u8, size: *mut usize) -> c_int;
    pub fn dfv_webp_code(s: *mut c_void, worker: c_int, y0: c_int, y1: c_int, range: *mut u32, buf: *mut *mut u8, doubled: *mut u64) -> u32;
    pub fn dfv_webp_argb(rgb: *const u8, stride: usize, w: c_int, rows: c_int, argb: *mut u32);
    pub fn dfv_webp_lossless(
        argb: *mut u32,
        w: c_int,
        h: c_int,
        cover: c_int,
        quality: f32,
        method: c_int,
        write: unsafe extern "C" fn(*const u8, usize, *const Picture) -> c_int,
        progress: unsafe extern "C" fn(c_int, *const Picture) -> c_int,
        user: *mut c_void,
        spread: unsafe extern "C" fn(c_int, unsafe extern "C" fn(*mut c_void, c_int), *mut c_void, c_int),
        threads: c_int,
    ) -> c_int;
    pub fn dfv_webp_alpha(
        a: *mut u8,
        argb: *mut u32,
        w: c_int,
        h: c_int,
        method: c_int,
        progress: unsafe extern "C" fn(c_int, *const Picture) -> c_int,
        user: *mut c_void,
        spread: unsafe extern "C" fn(c_int, unsafe extern "C" fn(*mut c_void, c_int), *mut c_void, c_int),
        threads: c_int,
        filter: *mut c_int,
        out: *mut *mut u8,
        size: *mut usize,
    ) -> c_int;
    pub fn dfv_webp_reference(
        rgb: *const u8,
        stride: usize,
        w: c_int,
        h: c_int,
        lossless: c_int,
        quality: f32,
        method: c_int,
        write: unsafe extern "C" fn(*const u8, usize, *const Picture) -> c_int,
        user: *mut c_void,
    ) -> c_int;
    /// `picture->custom_ptr`.
    pub fn dfv_webp_user(picture: *const Picture) -> *mut c_void;
    /// The function that says what the CPU has; libwebp asks it again
    /// whenever it finds another one here.
    #[link_name = "VP8GetCPUInfo"]
    static CPU_INFO: AtomicPtr<c_void>;
}

/// libwebp's own function while one of ours stands in its place.
static OWN: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// `CPUFeature` (`src/dsp/cpu.h`): SSE2 0, SSE3 1, slow SSSE3 2, SSE4.1 3,
/// AVX 4, AVX2 5.
unsafe extern "C" fn up_to_sse41(feature: c_int) -> c_int {
    if feature <= 3 {
        ask(feature)
    } else {
        0
    }
}

unsafe extern "C" fn up_to_sse2(feature: c_int) -> c_int {
    if feature == 0 {
        ask(feature)
    } else {
        0
    }
}

unsafe fn ask(feature: c_int) -> c_int {
    let own = OWN.load(Ordering::SeqCst);
    if own.is_null() {
        return 0;
    }
    // SAFETY: OWN holds what CPU_INFO held first, libwebp's x86CPUInfo.
    unsafe { std::mem::transmute::<*mut c_void, CpuInfo>(own)(feature) }
}

/// As `clib::hold_simd`: for pictures encoded afterwards, and read ones (by the
/// vendored crate). AVX2 is the best it has, so level 3 needs no hold.
pub fn hold_simd(level: i32) {
    image_webp::dfv::hold_simd(level);
    let ours = match level {
        1 => up_to_sse2 as CpuInfo as *mut c_void,
        2 => up_to_sse41 as CpuInfo as *mut c_void,
        _ => std::ptr::null_mut(),
    };
    // SAFETY: CPU_INFO is a pointer-sized, pointer-aligned global that
    // libwebp only reads.
    unsafe {
        if ours.is_null() {
            let own = OWN.load(Ordering::SeqCst);
            if !own.is_null() {
                CPU_INFO.store(own, Ordering::SeqCst);
            }
            return;
        }
        let _ = OWN.compare_exchange(std::ptr::null_mut(), CPU_INFO.load(Ordering::SeqCst), Ordering::SeqCst, Ordering::SeqCst);
        CPU_INFO.store(ours, Ordering::SeqCst);
    }
}
