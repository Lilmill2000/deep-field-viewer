//! libwebp 1.6.0, for its encoder (WebP export, PHASE5_DESIGN 5.1; reading
//! stays with the vendored image-webp). Declarations from `webp/encode.h`;
//! BSD-3-Clause with a patent grant.

use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicPtr, Ordering};

type CpuInfo = unsafe extern "C" fn(feature: c_int) -> c_int;

extern "C" {
    /// 0xMMmmrr.
    pub fn WebPGetEncoderVersion() -> c_int;
    /// Encodes 8-bit RGBA without loss into a buffer it makes (`WebPFree` it);
    /// returns the size, 0 on failure.
    pub fn WebPEncodeLosslessRGBA(rgba: *const u8, width: c_int, height: c_int, stride: c_int, output: *mut *mut u8) -> usize;
    pub fn WebPFree(ptr: *mut c_void);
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

/// As `clib::hold_simd`: for pictures encoded afterwards. AVX2 is the best
/// it has, so level 3 needs no hold.
pub fn hold_simd(level: i32) {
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
