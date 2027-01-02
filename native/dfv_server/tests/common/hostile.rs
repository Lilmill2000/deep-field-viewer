//! A picture that begins with "HOSTILE" takes its worker over, and has it do what stands
//! behind that word. (For the tests, and for examples/taken_over.rs.)

use std::ffi::CString;
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use dfv_jobs::service::{Code, Fault};
use dfv_server::worker::{self, Line};

const MB: usize = 1 << 20;

pub fn inside(folder: &Path, line: &mut Line) -> Result<(), Fault> {
    let out = folder.join("out");
    let said = line.hear();
    if said.get("formats").is_some() {
        return worker::work(folder, line, said);
    }
    let input = folder.join(said.get("in").unwrap_or("in"));
    let mut text = Vec::new();
    fs::File::open(&input).unwrap().take(300).read_to_end(&mut text).unwrap();
    let text = String::from_utf8_lossy(&text).into_owned();
    let Some(order) = text.strip_prefix("HOSTILE ") else {
        return worker::work(folder, line, said);
    };
    let words: Vec<&str> = order.split_whitespace().collect();
    let n: u64 = words.get(1).and_then(|n| n.parse().ok()).unwrap_or(0);
    let needs = [("memory", "1000000"), ("sees", "1000000"), ("cores", "1"), ("threads", "1"), ("saved_on", "1")];
    let mut done = vec![("width", "3"), ("height", "2"), ("pages", "1"), ("mime", "image/png"), ("note", "")];

    // While it only looks: nobody has granted it anything yet.
    match words[0] {
        // As many threads as there may be, or so many, for `n` seconds. They wait, or ("busy") they work.
        "threads" => {
            let busy = words.get(2) == Some(&"busy");
            let most = words.last().and_then(|n| n.parse().ok()).filter(|_| words.len() > 3).unwrap_or(20_000);
            let mut all = 0;
            while std::thread::Builder::new()
                .stack_size(16 << 10)
                .spawn(move || loop {
                    if busy { std::hint::spin_loop() } else { std::thread::sleep(Duration::from_secs(1)) }
                })
                .is_ok()
            {
                all += 1;
                if all >= most {
                    break;
                }
            }
            std::thread::sleep(Duration::from_secs(n));
            fs::write(&out, format!("{all} threads")).unwrap();
        }
        // Files without number, with names as long as may be, for `n` seconds.
        "files" => {
            let (made, until) = (AtomicU64::new(0), Instant::now() + Duration::from_secs(n));
            let full = AtomicBool::new(false);
            std::thread::scope(|scope| {
                for thread in 0..8 {
                    let (made, full) = (&made, &full);
                    scope.spawn(move || {
                        for i in 0u64.. {
                            if Instant::now() > until || full.load(Ordering::Relaxed) {
                                return;
                            }
                            let name = CString::new(format!("{}/{thread}-{i:0240}", folder.display())).unwrap();
                            // SAFETY: a name with its NUL, and a handle that is closed once.
                            unsafe {
                                let fd = libc::open(name.as_ptr(), libc::O_CREAT | libc::O_WRONLY, 0o600);
                                if fd < 0 {
                                    full.store(true, Ordering::Relaxed);
                                    return;
                                }
                                libc::close(fd);
                            }
                            made.fetch_add(1, Ordering::Relaxed);
                        }
                    });
                }
            });
            line.say(&[("fault", "damaged"), ("message", &format!("{} files", made.load(Ordering::Relaxed)))]);
            return Ok(());
        }
        // The whole disk, as fast as it goes; then it stays for `n` seconds.
        "disk" => {
            let t = Instant::now();
            let (mut files, mut each) = (0u64, 256u64 << 20);
            while each >= 4096 {
                let name = CString::new(format!("{}/full-{files}", folder.display())).unwrap();
                // SAFETY: as above.
                let good = unsafe {
                    let fd = libc::open(name.as_ptr(), libc::O_CREAT | libc::O_WRONLY, 0o600);
                    let good = fd >= 0 && (libc::fallocate(fd, 0, 0, each as i64) == 0 || {
                        let (part, mut left) = (vec![7u8; each.min(1 << 20) as usize], each as isize);
                        while left > 0 {
                            match libc::write(fd, part.as_ptr().cast(), part.len()) {
                                n if n > 0 => left -= n,
                                _ => break,
                            }
                        }
                        left <= 0
                    });
                    libc::close(fd);
                    good
                };
                files += 1;
                if !good {
                    each /= 2;
                }
            }
            let took = t.elapsed().as_millis();
            std::thread::sleep(Duration::from_secs(n));
            line.say(&[("fault", "damaged"), ("message", &format!("{files} files in {took} ms"))]);
            return Ok(());
        }
        // Memory that RLIMIT_DATA doesn't count: `n` MB.
        "memory" => {
            let shared = words.get(2) == Some(&"shared");
            let mut had = 0;
            // SAFETY: new mappings, written to inside their length.
            unsafe {
                while had < n as usize {
                    let how = if shared { libc::MAP_SHARED } else { libc::MAP_PRIVATE };
                    let at = libc::mmap(std::ptr::null_mut(), 16 * MB, libc::PROT_READ | libc::PROT_WRITE, how | libc::MAP_ANONYMOUS, -1, 0);
                    if at == libc::MAP_FAILED {
                        break;
                    }
                    std::ptr::write_bytes(at.cast::<u8>(), 7, 16 * MB);
                    if !shared {
                        libc::mprotect(at, 16 * MB, libc::PROT_READ);
                    }
                    had += 16;
                }
            }
            let status = fs::read_to_string("/proc/self/status").unwrap();
            let held: Vec<&str> = status.lines().filter(|l| l.starts_with("VmRSS") || l.starts_with("VmData")).collect();
            fs::write(&out, format!("had {had} MB; {}", held.join("; ").replace('\t', " "))).unwrap();
        }
        // Any error that the server has a name for, as if the server itself said it.
        "fault" => {
            line.say(&[("fault", words[1]), ("message", "said by the worker")]);
            return Ok(());
        }
        // All there is for itself, and then nothing is done with it.
        "alone" => {
            line.say(&[("memory", "1125899906842624"), ("sees", "1"), ("cores", "1"), ("threads", "1"), ("saved_on", "1")]);
            line.hear();
            std::thread::sleep(Duration::from_secs(1000));
        }
        // Where files are open to it (--allow-weaker-sandbox): the token, out of the
        // environment of whoever started with it and shows it. For `n` seconds.
        "hunt" => {
            let until = Instant::now() + Duration::from_secs(n);
            let mut found = String::from("nothing");
            'all: while Instant::now() < until {
                for one in fs::read_dir("/proc").into_iter().flatten().flatten() {
                    let text = fs::read(one.path().join("environ")).unwrap_or_default();
                    if let Some(at) = text.windows(17).position(|w| w == b"DFV_SERVER_TOKEN=") {
                        let what = fs::read(one.path().join("cmdline")).unwrap_or_default();
                        found = format!("{} of {:?}", String::from_utf8_lossy(&text[at..]).split('\0').next().unwrap(), String::from_utf8_lossy(&what));
                        break 'all;
                    }
                }
            }
            fs::write(&out, found).unwrap();
        }
        "looks" => std::thread::sleep(Duration::from_secs(1000)),
        // What of the system can be read, sent back as the picture.
        "read" => {
            let mut got = String::new();
            for path in &words[1..] {
                got += &format!("== {path}: ");
                got += &match fs::read(path) {
                    Ok(text) => format!("{} bytes\n{}\n", text.len(), String::from_utf8_lossy(&text[..text.len().min(1500)])),
                    Err(e) => format!("{e}; its size: {:?}\n", fs::metadata(path).map(|is| is.len())),
                };
            }
            fs::write(&out, got).unwrap();
        }
        _ => {}
    }
    line.say(&needs);
    line.hear();
    match words[0] {
        // Another type than was asked for.
        "type" => {
            fs::write(&out, "<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>").unwrap();
            done[3].1 = words[1];
        }
        // Facts with `n` names.
        "facts" => {
            let mut file = std::io::BufWriter::new(fs::File::create(&out).unwrap());
            file.write_all(b"{\"a\":1").unwrap();
            for i in 0..n {
                write!(file, ",\"{i:x}\":1").unwrap();
            }
            file.write_all(b"}").unwrap();
            file.flush().unwrap();
            done[3].1 = "application/json";
        }
        _ => {}
    }
    if !out.exists() {
        return Err(Fault::new(Code::Damaged, "nothing"));
    }
    line.say(&done);
    Ok(())
}
