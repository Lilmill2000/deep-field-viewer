//! What a worker that was taken over can do to the rest of the server, which no limit of its
//! own holds: the supervisor does (`worker::Watched`), and believes it little. This program is
//! its own server, whose workers obey (tests/common/hostile.rs).

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
#[path = "common/hostile.rs"]
mod hostile;
#[cfg(target_os = "linux")]
#[path = "common/server.rs"]
mod server;

#[cfg(target_os = "linux")]
#[global_allocator]
static ALLOC: dfv_server::worker::Alloc = dfv_server::worker::Alloc;

#[cfg(target_os = "linux")]
fn main() {
    use std::ffi::OsStr;

    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let first = args.first().and_then(|first| first.to_str());
    match first {
        Some("worker") => dfv_server::worker::run(args[1].as_ref(), hostile::inside),
        // (A test's server: `server::command` names its folder.)
        _ if std::env::var_os("DFV_SERVER_WORK").is_some() => return dfv_server::server::run(&args).unwrap(),
        _ => {}
    }
    server::PROGRAM.set(std::env::current_exe().unwrap()).unwrap();
    let tests: [(&str, fn()); 6] = [
        ("more_than_it_may_have", linux::more_than_it_may_have),
        ("looks_that_dont_end", linux::looks_that_dont_end),
        ("what_it_says_is_wrong", linux::what_it_says_is_wrong),
        ("types_nobody_asked_for", linux::types_nobody_asked_for),
        ("facts_with_many_names", linux::facts_with_many_names),
        ("ended_at_work", linux::ended_at_work),
    ];
    let only = args.iter().find(|a| !OsStr::to_string_lossy(a).starts_with('-'));
    let mut failed = 0;
    for (name, test) in tests {
        if only.is_some_and(|only| !name.contains(&*only.to_string_lossy())) {
            continue;
        }
        let good = std::panic::catch_unwind(test).is_ok();
        failed += usize::from(!good);
        println!("test {name} ... {}", if good { "ok" } else { "FAILED" });
    }
    println!("test result: {}. {failed} failed", if failed == 0 { "ok" } else { "FAILED" });
    std::process::exit(i32::from(failed > 0));
}

#[cfg(target_os = "linux")]
mod linux {
    use std::io::Write;
    use std::time::{Duration, Instant};

    use crate::server::{picture, until, Answer, Server, TOKEN};

    const SMALL: &str = "/v1/thumbnail?width=64&height=64";

    fn order(words: &str) -> Vec<u8> {
        format!("HOSTILE {words}\n").into_bytes()
    }

    fn small(s: &Server) -> Answer {
        s.post(SMALL, &picture(200, 100))
    }

    /// Threads, files and memory that isn't counted: it is ended for them, soon, and the
    /// others have their pictures meanwhile.
    pub fn more_than_it_may_have() {
        // (Some more than `worker::most_threads`, and no more: on Arm a thread's stack takes 128 KB at least, and 400 of them
        // are more than a worker may have while it looks. Then it ends by itself, before anybody sees to it.)
        let many = 64 + 4 * std::thread::available_parallelism().map_or(1, |n| n.get()) + 20;
        for (words, what) in [
            (&*format!("threads 20 asleep {many}"), "threads"),
            (&*format!("threads 20 busy {many}"), "threads"),
            ("files 20", "files"),
            ("memory 6000 private", "MB of memory"),
        ] {
            let s = Server::start(&["--memory", "256M"]);
            std::thread::scope(|scope| {
                let t = Instant::now();
                let bad = scope.spawn(|| s.post(SMALL, &order(words)));
                for _ in 0..10 {
                    let good = small(&s);
                    assert_eq!(good.status, 200, "beside {words}: {}", good.text_or_head());
                }
                let bad = bad.join().unwrap();
                println!("{words}: {} after {} ms", bad.text_or_head().lines().last().unwrap(), t.elapsed().as_millis());
                assert_eq!((bad.status, bad.code().as_str()), (500, "crashed"), "{words}: {}", bad.text());
                assert!(t.elapsed() < Duration::from_secs(10), "{words}: {:?}", t.elapsed());
            });
            let log = s.log();
            assert!(log.contains("is ended: it has ") && log.contains(what), "{log}");
            assert!(!log.contains("once more"), "{log}");
            assert_eq!((s.status("failed"), s.status("done")), (1, 10));
            until("it is cleaned up", || s.is_clean());
        }
        // Memory that is shared with nobody's file there is none of.
        let s = Server::start(&["--memory", "256M"]);
        let said = s.post(SMALL, &order("memory 6000 shared"));
        assert!(said.text().starts_with("had 0 MB"), "{}", said.text());
    }

    /// Two pictures can be looked at together. Those that take both places for ever lose them.
    pub fn looks_that_dont_end() {
        let s = Server::start(&["--jobs", "4", "--memory", "2G"]);
        std::thread::scope(|scope| {
            let t = Instant::now();
            // (The third is beside them from the beginning: alone, one may take its time.)
            let begun = s.begin(&format!("POST {SMALL}"), "Content-Length: 9\r\n", b"");
            let bad = [0, 1].map(|_| scope.spawn(|| s.post(SMALL, &order("looks"))));
            std::thread::sleep(Duration::from_millis(500));
            assert_eq!(small(&s).status, 200);
            assert!(t.elapsed() < Duration::from_secs(30), "{:?}", t.elapsed());
            for bad in bad {
                assert_eq!(bad.join().unwrap().code(), "timeout");
            }
            drop(begun);
        });
    }

    /// Codes that are the server's own, and one that no option of these could bring about.
    pub fn what_it_says_is_wrong() {
        let s = Server::start(&[]);
        let convert = "/v1/convert?format=png&crop=0,0,9,9";
        for code in ["unauthorized", "forbidden", "no_such_address", "bad_method", "too_slow", "too_large", "busy", "timeout", "bad_request", "teapot"] {
            let said = s.post(SMALL, &order(&format!("fault {code}")));
            assert_eq!((said.status, said.code().as_str()), (500, "crashed"), "{code}");
        }
        for (path, code, status) in [(SMALL, "damaged", 422), (SMALL, "unsupported", 415), (SMALL, "not_available", 501), (convert, "bad_request", 400)] {
            let said = s.post(path, &order(&format!("fault {code}")));
            assert_eq!((said.status, said.code().as_str()), (status, code));
        }
    }

    pub fn types_nobody_asked_for() {
        let s = Server::start(&[]);
        for (path, kind, good) in [
            ("/v1/thumbnail?width=64&format=jpeg", "image/svg+xml", false),
            ("/v1/thumbnail?width=64&format=jpeg", "application/json", false),
            ("/v1/thumbnail?width=64&format=jpeg", "image/png", false),
            ("/v1/thumbnail?width=64&format=jpeg", "image/jpeg", true),
            ("/v1/thumbnail?width=64", "image/png", true),
            ("/v1/thumbnail?width=64", "image/webp", false),
            ("/v1/info", "image/svg+xml", false),
            ("/fit?width=64&height=64", "image/svg+xml", false),
            ("/fit?width=64&height=64", "image/webp", true),
        ] {
            let said = s.post(path, &order(&format!("type {kind}")));
            assert_eq!(said.status == 200, good, "{path} {kind}: {}", said.text_or_head());
        }
    }

    /// Imaginary's words for them are found by the supervisor, in no time.
    pub fn facts_with_many_names() {
        let s = Server::start(&[]);
        let t = Instant::now();
        assert_eq!(s.post("/info", &order("facts 400000")).status, 200);
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    }

    /// Of a picture that was at work when the server ended nothing stays on the disk.
    pub fn ended_at_work() {
        let mut s = Server::start(&[]);
        let body = [order("looks"), picture(300, 200)].concat();
        let mut at_work = s.begin(&format!("POST {SMALL}"), &format!("Content-Length: {}\r\n", body.len()), &body);
        let mut half = s.begin(&format!("POST {SMALL}"), "Content-Length: 5000\r\n", &[1; 1000]);
        until("both are there", || s.status("waiting") == 2);
        std::thread::sleep(Duration::from_millis(300));
        s.signal(libc::SIGTERM);
        assert!(s.child.wait().unwrap().success());
        let _ = (at_work.flush(), half.flush());
        let left: Vec<_> = std::fs::read_dir(&s.work).unwrap().map(|one| one.unwrap().file_name()).collect();
        assert!(left.is_empty(), "{left:?}");
        // And the next one starts there.
        assert_eq!(small(&Server::on(s.work.clone(), &[], TOKEN)).status, 200);
    }
}
