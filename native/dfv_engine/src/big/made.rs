//! Camera RAWs and JPEG XLs made for the tests, of several groups or tiles.

use std::ffi::c_void;
use std::mem::zeroed;
use std::ptr::null;

use crate::clib::jxl::*;

pub const W: usize = 1101;
pub const H: usize = 903;

/// Slopes, noise, and the same few shapes again and again, as letters are.
pub fn picture() -> Vec<u8> {
    let mut v = Vec::with_capacity(W * H * 3);
    let mut x = 0x9E37_79B9u32;
    for y in 0..H {
        for c in 0..W {
            x = x.wrapping_mul(0x915F_77F5).wrapping_add(0x2C1B_3C6D);
            if c < W / 2 {
                let n = if (c / 211 + y / 97) % 3 == 0 { x >> 27 } else { 0 };
                v.extend([(c * 200 / W) as u8 + n as u8, (y * 220 / H) as u8, ((c / 40 + y / 7) % 200) as u8 + (n / 2) as u8]);
            } else {
                // One of 26 shapes, in a cell of 15 by 26.
                let (letter, dx, dy) = ((c / 15 * 7 + y / 26 * 11) as u32 % 26, c % 15, y % 26);
                let ink = dx < 10 && dy < 14 && (letter + 3).wrapping_mul(0x9E37_79B1).wrapping_mul((dy / 2 * 5 + dx / 2 + 1) as u32) >> 31 == 1;
                v.extend([if ink { 20 } else { 250 }; 3]);
            }
        }
    }
    v
}

fn le(values: &[u32], size: usize) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()[..size].to_vec()).collect()
}

/// A DNG of `px`: a Bayer sensor's samples, or three a pixel, in strips or, where `piece`
/// is less wide than the picture, in tiles.
pub fn dng(px: &[u8], colours: bool, piece: (usize, usize), turn: u32) -> Vec<u8> {
    let sample = |x: usize, y: usize, c: usize| px[(y.min(H - 1) * W + x.min(W - 1)) * 3 + c] as u32 * 15 + 64;
    let mut f = b"II*\0\0\0\0\0".to_vec();
    let (mut at, mut len) = (Vec::new(), Vec::new());
    for y in (0..H).step_by(piece.1) {
        for x in (0..W).step_by(piece.0) {
            at.push(f.len() as u32);
            let rows = if piece.0 < W { piece.1 } else { piece.1.min(H - y) };
            for r in y..y + rows {
                let of = |c: usize| if colours { 0..3 } else { (r + c) % 2 + r % 2..(r + c) % 2 + r % 2 + 1 };
                f.extend(le(&(x..x + piece.0).flat_map(|c| of(c).map(move |i| sample(c, r, i))).collect::<Vec<u32>>(), 2));
            }
            len.push(f.len() as u32 - at[at.len() - 1]);
        }
    }
    let n = if colours { 3 } else { 1 };
    let text = |t: &[u8]| t.iter().map(|&b| b as u32).collect::<Vec<u32>>();
    // Number, type, values.
    let mut tags = vec![
        (254, 4, vec![0]),
        (256, 4, vec![W as u32]),
        (257, 4, vec![H as u32]),
        (258, 3, vec![16; n]),
        (259, 3, vec![1]),
        (262, 3, vec![if colours { 34892 } else { 32803 }]),
        (271, 2, text(b"None\0")),
        (272, 2, text(b"Such\0")),
        (274, 3, vec![turn]),
        (277, 3, vec![n as u32]),
        (50706, 1, vec![1, 4, 0, 0]),
        (50708, 2, text(b"None Such\0")),
        (50714, 3, vec![64; n]),
        (50717, 3, vec![4000; n]),
        (50721, 10, [9, -3, -1, -4, 12, 2, 0, 2, 5].into_iter().flat_map(|v: i32| [v as u32, 10]).collect()),
        (50728, 5, vec![5, 10, 10, 10, 7, 10]),
        (50778, 3, vec![21]),
    ];
    if !colours {
        tags.extend([(33421, 3, vec![2, 2]), (33422, 1, vec![0, 1, 1, 2])]);
    }
    if piece.0 < W {
        tags.extend([(322, 4, vec![piece.0 as u32]), (323, 4, vec![piece.1 as u32]), (324, 4, at), (325, 4, len)]);
    } else {
        tags.extend([(273, 4, at), (278, 4, vec![piece.1 as u32]), (279, 4, len)]);
    }
    tags.sort();
    let mut list = le(&[tags.len() as u32], 2);
    for (tag, kind, values) in &tags {
        let (size, each) = match *kind {
            1 | 2 => (1, 1),
            3 => (2, 1),
            5 | 10 => (4, 2),
            _ => (4, 1),
        };
        let mut bytes = le(values, size);
        if bytes.len() > 4 {
            f.resize(f.len().next_multiple_of(4), 0);
            let far = f.len() as u32;
            f.extend(&bytes);
            bytes = far.to_le_bytes().to_vec();
        }
        bytes.resize(4, 0);
        list.extend(le(&[*tag, *kind], 2));
        list.extend(le(&[(values.len() / each) as u32], 4));
        list.extend(bytes);
    }
    f.resize(f.len().next_multiple_of(4), 0);
    let first = f.len() as u32;
    f[4..8].copy_from_slice(&first.to_le_bytes());
    f.extend(list);
    f.extend([0; 4]);
    f
}

/// A film of two frames, 300 x 600 pixels of one colour each, one in the other's place (by
/// imagecodecs: what sets a frame's header isn't bound here).
pub fn film() -> Vec<u8> {
    let hex = "ff0aba1260a5a00900c4040802010054010000c0011cc0011cc0011c002b59918282c23d3b817395ccbf04459a83d7c8d737b9b177c543fcc7bbfb346b5caf1eedeaef7b3036\
        f757a07ceed93ff57ab697fa7aff25f25084894db27d3b1b00200000a4a008d26330311088e1010000980000033e032600b003033e032600b003033e032600b003033e032600\
        b003033e032600b003033e032600b0030802050048010000c0011cc0011cc0011c002b59918282c23d3b817395ccbf04459a83d7c8d737b9b177c543fcc7bbfb346b5caf1eed\
        eaef7b3036f757a07ceed93ff57ab697fa7aff25f25084894db27d3b1b00200000a4a0c889d9567500000026000043d80408a09e0243d80408a09e0243d80408a09e0243d804\
        08a09e0243d80408a09e0243d80408a09e02";
    (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect()
}

/// The codestream of a JPEG XL in its container, in so many boxes.
pub fn in_boxes(code: &[u8], boxes: usize) -> Vec<u8> {
    let mut file = b"\0\0\0\x0cJXL \r\n\x87\n\0\0\0\x14ftypjxl \0\0\0\0jxl ".to_vec();
    let parts = code.chunks(code.len().div_ceil(boxes));
    let last = parts.len() - 1;
    for (i, part) in parts.enumerate() {
        file.extend((part.len() as u32 + 12).to_be_bytes());
        file.extend(b"jxlp");
        file.extend((i as u32 | if i == last { 1 << 31 } else { 0 }).to_be_bytes());
        file.extend(part);
    }
    file
}

/// A JPEG XL of `px`: without loss, or with one of this distance; `options` as
/// `JxlEncoderFrameSettingId` numbers them.
pub fn jxl(px: &[u8], distance: Option<f32>, options: &[(i32, i64)]) -> Vec<u8> {
    let mut file = Vec::new();
    // SAFETY: the calls in the order encode.h gives; the numbers of the structs are plain.
    unsafe {
        let enc = JxlEncoderCreate(null());
        let ok = |status, call: &str| assert_eq!(status, ENC_SUCCESS, "{call}: {}", JxlEncoderGetError(enc));
        let mut info: BasicInfo = zeroed();
        JxlEncoderInitBasicInfo(&mut info);
        (info.xsize, info.ysize, info.bits_per_sample) = (W as u32, H as u32, 8);
        info.uses_original_profile = distance.is_none() as i32;
        ok(JxlEncoderSetBasicInfo(enc, &info), "info");
        let mut srgb: ColorEncoding = zeroed();
        JxlColorEncodingSetToSRGB(&mut srgb, 0);
        ok(JxlEncoderSetColorEncoding(enc, &srgb), "colour");
        let frame = JxlEncoderFrameSettingsCreate(enc, null());
        match distance {
            Some(d) => ok(JxlEncoderSetFrameDistance(frame, d), "distance"),
            None => ok(JxlEncoderSetFrameLossless(frame, 1), "lossless"),
        }
        for &(id, value) in options {
            ok(JxlEncoderFrameSettingsSetOption(frame, id, value), "option");
        }
        let format = PixelFormat { num_channels: 3, data_type: TYPE_UINT8, endianness: 0, align: 0 };
        ok(JxlEncoderAddImageFrame(frame, &format, px.as_ptr() as *const c_void, px.len()), "frame");
        JxlEncoderCloseInput(enc);
        let mut piece = vec![0u8; 1 << 20];
        loop {
            let (mut next, mut left) = (piece.as_mut_ptr(), piece.len());
            let status = JxlEncoderProcessOutput(enc, &mut next, &mut left);
            file.extend_from_slice(&piece[..piece.len() - left]);
            if status == ENC_SUCCESS {
                break;
            }
            assert_eq!(status, ENC_NEED_MORE_OUTPUT);
        }
        JxlEncoderDestroy(enc);
    }
    file
}
