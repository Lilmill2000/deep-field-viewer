//! Literal-only ("Huffman only") deflate writer.
//!
//! Filtered photographic pixels are noise-like: LZ77 finds nothing useful in
//! them and zlib's short far matches actually cost bits. All the gain is in
//! entropy coding, so this writer emits nothing but dynamic-Huffman blocks of
//! literals (or stored blocks when even that does not pay). It is a plain
//! RFC 1951 stream that every inflater reads.

const MAX_LEN: u32 = 14; // 4 codes of 14 bits + 7 pending bits fit one 64-bit word
const NSYM: usize = 257; // literals 0..=255 and end-of-block

/// Code lengths of a length-limited Huffman code. `lens` is zeroed for unused symbols.
pub fn build_lengths(freq: &[u32], max_len: u32, lens: &mut [u8]) {
    let n_all = freq.len();
    debug_assert!(n_all <= 288 && lens.len() >= n_all);
    for l in lens[..n_all].iter_mut() {
        *l = 0;
    }
    let mut used = [0u64; 288];
    let mut n = 0;
    for (s, &f) in freq.iter().enumerate() {
        if f != 0 {
            used[n] = ((f as u64) << 16) | s as u64;
            n += 1;
        }
    }
    if n == 0 {
        return;
    }
    if n == 1 {
        lens[(used[0] & 0xFFFF) as usize] = 1;
        return;
    }
    let used = &mut used[..n];
    used.sort_unstable();
    // Two-queue Huffman: leaves 0..n (ascending), internal nodes n..2n-1 (made in ascending order).
    let mut weight = [0u64; 576];
    let mut parent = [0u16; 576];
    for i in 0..n {
        weight[i] = used[i] >> 16;
    }
    let (mut leaf, mut inner, mut next) = (0usize, n, n);
    while next < 2 * n - 1 {
        let mut pick = || {
            if leaf < n && (inner >= next || weight[leaf] <= weight[inner]) {
                leaf += 1;
                leaf - 1
            } else {
                inner += 1;
                inner - 1
            }
        };
        let a = pick();
        let b = pick();
        weight[next] = weight[a] + weight[b];
        parent[a] = next as u16;
        parent[b] = next as u16;
        next += 1;
    }
    let mut depth = [0u8; 576];
    let root = 2 * n - 2;
    for k in (0..root).rev() {
        depth[k] = depth[parent[k] as usize] + 1;
    }
    // Histogram of lengths, folding anything too long into max_len, then repair Kraft's sum.
    let max = max_len as usize;
    let mut count = [0u32; 64];
    for k in 0..n {
        count[(depth[k] as usize).min(max)] += 1;
    }
    let mut total: u64 = 0;
    for l in 1..=max {
        total += (count[l] as u64) << (max - l);
    }
    while total > 1u64 << max {
        count[max] -= 1;
        for l in (1..max).rev() {
            if count[l] != 0 {
                count[l] -= 1;
                count[l + 1] += 2;
                break;
            }
        }
        total -= 1;
    }
    // Rarest symbols get the longest codes.
    let mut i = 0;
    for l in (1..=max).rev() {
        for _ in 0..count[l] {
            lens[(used[i] & 0xFFFF) as usize] = l as u8;
            i += 1;
        }
    }
}

/// Canonical codes for `lens`, bit-reversed so they can be written LSB first.
pub fn build_codes(lens: &[u8], codes: &mut [u16]) {
    let mut count = [0u16; 16];
    for &l in lens {
        count[l as usize] += 1;
    }
    count[0] = 0;
    let mut next = [0u16; 16];
    let mut code = 0u16;
    for l in 1..16 {
        code = (code + count[l - 1]) << 1;
        next[l] = code;
    }
    for (s, &l) in lens.iter().enumerate() {
        if l != 0 {
            let c = next[l as usize];
            next[l as usize] += 1;
            codes[s] = c.reverse_bits() >> (16 - l as u32);
        }
    }
}

pub fn histogram(data: &[u8]) -> [u32; 256] {
    let mut h = [[0u32; 256]; 4];
    let mut it = data.chunks_exact(4);
    for c in &mut it {
        h[0][c[0] as usize] += 1;
        h[1][c[1] as usize] += 1;
        h[2][c[2] as usize] += 1;
        h[3][c[3] as usize] += 1;
    }
    for &b in it.remainder() {
        h[0][b as usize] += 1;
    }
    let mut out = [0u32; 256];
    for i in 0..256 {
        out[i] = h[0][i] + h[1][i] + h[2][i] + h[3][i];
    }
    out
}

/// Bit writer over a caller-sized buffer (the caller guarantees room, with 8 bytes of slack).
struct Bits {
    p: *mut u8,
    buf: u64,
    cnt: u32,
}

impl Bits {
    #[inline(always)]
    unsafe fn flush(&mut self) {
        std::ptr::write_unaligned(self.p as *mut u64, self.buf.to_le());
        self.p = self.p.add((self.cnt >> 3) as usize);
        self.buf >>= self.cnt & !7;
        self.cnt &= 7;
    }
    /// n <= 32, and at most 7 bits pending on entry.
    #[inline(always)]
    unsafe fn put(&mut self, v: u32, n: u32) {
        self.buf |= (v as u64) << self.cnt;
        self.cnt += n;
        self.flush();
    }
    /// Pad with zero bits to a byte boundary.
    #[inline(always)]
    unsafe fn align(&mut self) {
        if self.cnt != 0 {
            self.cnt = 8;
            self.flush();
        }
    }
}

struct Block {
    lens: [u8; NSYM],
    cl_lens: [u8; 19],
    cl_codes: [u16; 19],
    /// (symbol, extra bits, extra value) of the run-length coded code lengths
    rle: [(u8, u8, u8); NSYM + 2],
    n_rle: usize,
    hclen: usize,
    header_bits: u64,
    data_bits: u64,
}

const CL_ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

fn plan_block(hist: &[u32; 256]) -> Block {
    let mut freq = [0u32; NSYM];
    freq[..256].copy_from_slice(hist);
    freq[256] = 1;
    let mut b = Block {
        lens: [0; NSYM],
        cl_lens: [0; 19],
        cl_codes: [0; 19],
        rle: [(0, 0, 0); NSYM + 2],
        n_rle: 0,
        hclen: 4,
        header_bits: 0,
        data_bits: 0,
    };
    build_lengths(&freq, MAX_LEN, &mut b.lens);
    b.data_bits = (0..NSYM).map(|s| freq[s] as u64 * b.lens[s] as u64).sum();
    // 257 literal/length lengths, then two distance codes of one bit each (never used;
    // zlib writes the same so that every decoder is happy).
    let mut all = [0u8; NSYM + 2];
    all[..NSYM].copy_from_slice(&b.lens);
    all[NSYM] = 1;
    all[NSYM + 1] = 1;
    let mut cl_freq = [0u32; 19];
    let mut i = 0;
    while i < all.len() {
        let v = all[i];
        let mut run = 1;
        while i + run < all.len() && all[i + run] == v {
            run += 1;
        }
        i += run;
        let mut push = |b: &mut Block, sym: u8, bits: u8, val: u8| {
            b.rle[b.n_rle] = (sym, bits, val);
            b.n_rle += 1;
            cl_freq[sym as usize] += 1;
        };
        if v == 0 {
            while run >= 11 {
                let r = run.min(138);
                push(&mut b, 18, 7, (r - 11) as u8);
                run -= r;
            }
            if run >= 3 {
                push(&mut b, 17, 3, (run - 3) as u8);
                run = 0;
            }
        } else {
            push(&mut b, v, 0, 0);
            run -= 1;
            while run >= 3 {
                let r = run.min(6);
                push(&mut b, 16, 2, (r - 3) as u8);
                run -= r;
            }
        }
        for _ in 0..run {
            push(&mut b, v, 0, 0);
        }
    }
    build_lengths(&cl_freq, 7, &mut b.cl_lens);
    if cl_freq.iter().filter(|&&f| f != 0).count() == 1 {
        // A lone code-length symbol: give it a partner so the code is complete.
        let other = if b.cl_lens[0] == 0 { 0 } else { 1 };
        b.cl_lens[other] = 1;
    }
    build_codes(&b.cl_lens, &mut b.cl_codes);
    b.hclen = 19;
    while b.hclen > 4 && b.cl_lens[CL_ORDER[b.hclen - 1]] == 0 {
        b.hclen -= 1;
    }
    let mut bits = 3 + 5 + 5 + 4 + 3 * b.hclen as u64;
    for k in 0..b.n_rle {
        let (sym, extra, _) = b.rle[k];
        bits += b.cl_lens[sym as usize] as u64 + extra as u64;
    }
    b.header_bits = bits;
    b
}

/// Exact number of bits `deflate_literals` would write for one block of `data`
/// (without any closing marker).
pub fn block_cost_bits(data: &[u8]) -> u64 {
    let hist = histogram(data);
    let b = plan_block(&hist);
    let stored = 8 * data.len() as u64 + 40 * (data.len() as u64).div_ceil(65535).max(1);
    (b.header_bits + b.data_bits).min(stored)
}

/// Size in bytes of `data` coded as blocks of `block` bytes.
pub fn cost_bytes(data: &[u8], block: usize) -> u64 {
    let bits: u64 = data.chunks(block.max(1)).map(block_cost_bits).sum();
    bits.div_ceil(8)
}

/// Worst-case output of `deflate_literals`.
pub fn bound(len: usize, block: usize) -> usize {
    let blocks = len / block.max(1) + 1;
    len + len / 16000 * 5 + blocks * 16 + 64
}

/// Append `data` to `out` as deflate blocks of literals.
///
/// With `last` false the output ends on a byte boundary with an empty stored
/// block (what zlib's Z_SYNC_FLUSH writes), so more deflate data can follow;
/// with `last` true the final block is marked as the end of the stream.
///
/// The room for the worst case is set aside first; NoMemory when it cannot be
/// had (`out` is then as it was).
pub fn deflate_literals(data: &[u8], block: usize, last: bool, out: &mut Vec<u8>) -> Result<(), crate::NoMemory> {
    let block = block.max(1024);
    crate::could_be::<u8>(out.len(), bound(data.len(), block))?;
    out.try_reserve(bound(data.len(), block)).map_err(|_| crate::NoMemory)?;
    let start = out.len();
    unsafe {
        let base = out.as_mut_ptr().add(start);
        let mut w = Bits { p: base, buf: 0, cnt: 0 };
        let n_blocks = data.len().div_ceil(block).max(1);
        for (k, chunk) in data.chunks(block).enumerate() {
            let fin = (last && k + 1 == n_blocks) as u32;
            let hist = histogram(chunk);
            let b = plan_block(&hist);
            let stored = 8 * chunk.len() as u64 + 40 * (chunk.len() as u64).div_ceil(65535);
            if b.header_bits + b.data_bits >= stored {
                let n_parts = chunk.len().div_ceil(65535);
                for (j, part) in chunk.chunks(65535).enumerate() {
                    w.put(fin & (j + 1 == n_parts) as u32, 3); // BTYPE 00
                    w.align();
                    w.put(part.len() as u32 | ((!part.len() as u32 & 0xFFFF) << 16), 32);
                    std::ptr::copy_nonoverlapping(part.as_ptr(), w.p, part.len());
                    w.p = w.p.add(part.len());
                }
                continue;
            }
            w.put(fin | (2 << 1), 3); // BTYPE 10: dynamic Huffman
            w.put(0, 5); // HLIT: 257 codes
            w.put(1, 5); // HDIST: 2 codes
            w.put(b.hclen as u32 - 4, 4);
            for &s in &CL_ORDER[..b.hclen] {
                w.put(b.cl_lens[s] as u32, 3);
            }
            for k in 0..b.n_rle {
                let (sym, extra, val) = b.rle[k];
                w.put(b.cl_codes[sym as usize] as u32, b.cl_lens[sym as usize] as u32);
                if extra != 0 {
                    w.put(val as u32, extra as u32);
                }
            }
            let mut codes = [0u16; NSYM];
            build_codes(&b.lens, &mut codes);
            let mut tab = [0u32; 256];
            for s in 0..256 {
                tab[s] = codes[s] as u32 | ((b.lens[s] as u32) << 16);
            }
            let mut it = chunk.chunks_exact(4);
            let (mut buf, mut cnt, mut p) = (w.buf, w.cnt, w.p);
            for c in &mut it {
                let e0 = tab[c[0] as usize];
                let e1 = tab[c[1] as usize];
                let e2 = tab[c[2] as usize];
                let e3 = tab[c[3] as usize];
                buf |= ((e0 & 0xFFFF) as u64) << cnt;
                cnt += e0 >> 16;
                buf |= ((e1 & 0xFFFF) as u64) << cnt;
                cnt += e1 >> 16;
                buf |= ((e2 & 0xFFFF) as u64) << cnt;
                cnt += e2 >> 16;
                buf |= ((e3 & 0xFFFF) as u64) << cnt;
                cnt += e3 >> 16;
                std::ptr::write_unaligned(p as *mut u64, buf.to_le());
                p = p.add((cnt >> 3) as usize);
                buf >>= cnt & !7;
                cnt &= 7;
            }
            w.buf = buf;
            w.cnt = cnt;
            w.p = p;
            for &c in it.remainder() {
                w.put(codes[c as usize] as u32, b.lens[c as usize] as u32);
            }
            w.put(codes[256] as u32, b.lens[256] as u32);
        }
        if data.is_empty() {
            // Nothing to code: an empty fixed-Huffman block (BTYPE 01 + end-of-block).
            w.put(last as u32 | (1 << 1), 3);
            w.put(0, 7);
        }
        if last {
            w.align();
        } else {
            w.put(0, 3);
            w.align();
            w.put(0xFFFF_0000, 32);
        }
        let written = w.p.offset_from(base) as usize;
        debug_assert!(start + written <= out.capacity());
        out.set_len(start + written);
    }
    Ok(())
}
