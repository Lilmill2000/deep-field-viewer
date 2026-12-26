//! DFV CHANGE (P6-W5d): buffers that grow with the frame, for work that can't hand an error
//! back. `vec![0.0; n]` ends the program when it is refused memory; this ends the develop:
//! it unwinds with [`NoRoom`], through rayon's threads as well, and who called it says so.

/// What the develop unwinds with (`std::panic::catch_unwind`): there was no memory for a buffer.
pub struct NoRoom;

/// # Safety
/// All bits 0 are a value of the type, and it is not of size 0.
pub(crate) unsafe trait Zero: Copy {}
// SAFETY: 0.
unsafe impl Zero for u8 {}
// SAFETY: 0.
unsafe impl Zero for u16 {}
// SAFETY: 0.0.
unsafe impl Zero for f32 {}
// SAFETY: 0.0, three times.
unsafe impl Zero for [f32; 3] {}

/// `n` zeros, the system's own as `vec!` has them.
#[inline(never)]
pub(crate) fn zeros<T: Zero>(n: usize) -> Vec<T> {
    let layout = std::alloc::Layout::array::<T>(n).unwrap_or_else(|_| none());
    if n == 0 {
        return Vec::new();
    }
    // SAFETY: the size is not 0; `n` values whose bits may all be 0 (`Zero`), from the global
    // allocator and the vector's own.
    unsafe {
        let p = std::alloc::alloc_zeroed(layout) as *mut T;
        if p.is_null() { none() } else { Vec::from_raw_parts(p, n, n) }
    }
}

/// Room in `v` for `n` values in all.
#[inline(never)]
pub(crate) fn reserve<T>(v: &mut Vec<T>, n: usize) {
    if v.try_reserve(n.saturating_sub(v.len())).is_err() {
        none()
    }
}

#[cold]
#[inline(never)]
fn none() -> ! {
    // (Without the hook's message: this is no fault.)
    std::panic::resume_unwind(Box::new(NoRoom))
}
