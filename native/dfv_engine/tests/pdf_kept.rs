//! What is kept of a PDF for the next one (P6-F18b): the fonts that no file holds, no more
//! of them than are told, and nothing that one document could show in another.
//!
//! Its own test binary: the allocator counts every live byte, so nothing else may run
//! beside it.

use std::alloc::{GlobalAlloc, Layout, System};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use dfv_engine::budget::Budget;
use dfv_engine::how::How;
use dfv_engine::store::Store;

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call is passed on to `System` as it came.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            LIVE.fetch_add(l.size(), Ordering::SeqCst);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) };
        LIVE.fetch_sub(l.size(), Ordering::SeqCst);
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// A page of 600 x 800 with these letters in fonts by these names, each in so many sizes.
fn letters(fonts: &[&str], more: &str, text: &str, sizes: usize) -> Vec<u8> {
    let mut content = String::new();
    for i in 0..fonts.len() {
        for s in 0..sizes {
            content += &format!("BT /F{i} {} Tf 1 0 0 1 {} {} Tm ({text}) Tj ET\n", 8 + s, 10 + s * 25, 20 + i * 40);
        }
    }
    let named = |(i, name): (usize, &&str)| format!("/F{i} << /Type /Font /Subtype /TrueType /BaseFont /{name} {more} >> ");
    let named: String = fonts.iter().enumerate().map(named).collect();
    let mut out = b"%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n2 0 obj\n<< /Type /Pages /Count 1 /Kids [3 0 R] >>\nendobj\n".to_vec();
    out.extend(format!("3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R /Resources << /Font << {named}>> >> >>\nendobj\n").bytes());
    out.extend(format!("4 0 obj\n<< /Length {} >>\nstream\n{content}\nendstream\nendobj\ntrailer\n<< /Size 5 /Root 1 0 R >>\n%%EOF\n", content.len()).bytes());
    out
}

struct Seen {
    rgb: Vec<u8>,
    /// What is told, without the file and the parts of the page that is drawn.
    told: u64,
}

fn show(dir: &Path, name: &str, data: &[u8]) -> Seen {
    let file: PathBuf = dir.join(name);
    std::fs::write(&file, data).unwrap();
    let store = Store::open_how(&file, Budget { ram: 16 << 30, workers: 4 }, How::default()).unwrap();
    let mut frame = store.frame().unwrap();
    store.load(&frame).unwrap();
    Seen { rgb: frame.rows().to_vec(), told: store.holds() - data.len() as u64 - (48 << 20) }
}

/// The bytes there are once the threads of the documents before are done.
fn live(dir: &Path) -> (usize, u64) {
    let told = show(dir, "empty.pdf", &letters(&[], "", "", 0)).told;
    std::thread::sleep(std::time::Duration::from_millis(300));
    (LIVE.load(Ordering::SeqCst), told)
}

const STANDARD: [&str; 14] = [
    "Helvetica", "Helvetica-Bold", "Helvetica-Oblique", "Helvetica-BoldOblique", "Times-Roman", "Times-Bold", "Times-Italic",
    "Times-BoldItalic", "Courier", "Courier-Bold", "Courier-Oblique", "Courier-BoldOblique", "Symbol", "ZapfDingbats",
];
const SYSTEM: [&str; 16] = [
    "ArialMT", "Arial-BoldMT", "Arial-ItalicMT", "Arial-BoldItalicMT", "TimesNewRomanPSMT", "TimesNewRomanPS-BoldMT", "Calibri", "Verdana",
    "SegoeUI", "Georgia", "CourierNewPSMT", "Tahoma", "Consolas", "ComicSansMS", "TrebuchetMS", "Calibri-Bold",
];

#[test]
fn what_is_kept_for_the_next() {
    let dir = std::env::temp_dir().join(format!("dfv_pdf_kept_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let all = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    // (The names of the system's fonts are read once, and stay.)
    show(&dir, "first.pdf", &letters(&["NoSuchFont"], "", "A", 1));
    let (none, before) = live(&dir);
    let mut most = 0;
    for (name, fonts) in [("standard", &STANDARD[..]), ("system", &SYSTEM[..]), ("both", &STANDARD[..])] {
        let first = show(&dir, "a.pdf", &letters(fonts, "", all, 24));
        let (now, told) = live(&dir);
        let took = now.saturating_sub(none + first.rgb.capacity());
        println!("{name}: {took} bytes are kept, told {before} -> {told}");
        assert!(took as u64 <= told, "{name}: {took} bytes are kept, {told} told");
        assert!(told <= 8 << 20, "{name}: {told}");
        most = most.max(told);
        let again = show(&dir, "b.pdf", &letters(fonts, "", all, 24));
        assert!(first.rgb == again.rgb, "{name}: another picture with the fonts that were kept");
    }
    assert!(most > before);

    // A document that gives a font's name to letters in another order, or to other widths,
    // changes nothing in the next.
    let usual = letters(&["ArialMT", "Helvetica"], "", "Abc abc", 3);
    let want = show(&dir, "usual.pdf", &usual).rgb;
    for odd in ["/Encoding << /Differences [65 /W 97 /x /y /z] >>", "/FirstChar 65 /LastChar 67 /Widths [100 900 100]", "/FontDescriptor << /Flags 70 /ItalicAngle -20 >>"] {
        let other = show(&dir, "odd.pdf", &letters(&["ArialMT", "Helvetica"], odd, "Abc abc", 3)).rgb;
        assert!(other != want, "{odd}");
        assert!(show(&dir, "usual.pdf", &usual).rgb == want, "{odd}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}
