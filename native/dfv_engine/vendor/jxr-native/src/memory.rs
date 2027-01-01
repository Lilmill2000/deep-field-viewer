//! DFV CHANGE, this file: room for what grows with the picture. A refused `vec![0; n]` or
//! `resize` ends the program; these end the call with a panic that carries [`NoMemory`],
//! which no hook is told of and the caller catches.

/// What a call unwinds with when the memory for its samples or coefficients is refused.
#[derive(Debug)]
pub struct NoMemory;

fn refused<E>(_: E) {
    std::panic::resume_unwind(Box::new(NoMemory))
}

/// Room for `more` elements behind those there are, as `Vec::reserve` makes it.
pub(crate) fn reserve<T>(of: &mut Vec<T>, more: usize) {
    of.try_reserve(more).unwrap_or_else(refused);
}

/// The same as `Vec::reserve_exact` makes it.
pub(crate) fn reserve_exact<T>(of: &mut Vec<T>, more: usize) {
    of.try_reserve_exact(more).unwrap_or_else(refused);
}

/// `Vec::with_capacity`.
pub(crate) fn with_capacity<T>(n: usize) -> Vec<T> {
    let mut made = Vec::new();
    reserve_exact(&mut made, n);
    made
}

/// `Vec::resize`.
pub(crate) fn resize<T: Clone>(of: &mut Vec<T>, n: usize, with: T) {
    reserve(of, n.saturating_sub(of.len()));
    of.resize(n, with);
}

/// `vec![with; n]`.
pub(crate) fn filled<T: Clone>(with: T, n: usize) -> Vec<T> {
    let mut made = with_capacity(n);
    made.resize(n, with);
    made
}
