//! The window's name on Wayland, against a compositor of the test's own over a pair
//! of sockets: it speaks the few words of the protocol that are needed. (No desktop
//! is asked, and nothing is shown.)

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{channel, Receiver, Sender};

use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::wl_compositor::{self, WlCompositor};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_surface::{self, WlSurface};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};

use super::super::foreign::export;

/// Serve the globals named until the other end goes; what was done is told.
fn compositor(mut sock: UnixStream, globals: &'static [(&'static str, u32)], tell: Sender<String>) {
    let mut are: HashMap<u32, String> = HashMap::from([(1, "wl_display".into())]);
    let mut say = sock.try_clone().unwrap();
    let bytes = |object: u32, code: u32, args: &[u32]| -> Vec<u8> {
        let words = [object, ((8 + args.len() as u32 * 4) << 16) | code];
        words.iter().chain(args).flat_map(|w| w.to_ne_bytes()).collect()
    };
    let mut event = |object: u32, code: u32, args: &[u32]| say.write_all(&bytes(object, code, args));
    let text = |s: &str| -> Vec<u32> {
        let mut b = s.as_bytes().to_vec();
        b.push(0);
        let n = b.len() as u32;
        b.resize(b.len().next_multiple_of(4), 0);
        std::iter::once(n).chain(b.chunks(4).map(|c| u32::from_ne_bytes(c.try_into().unwrap()))).collect()
    };
    let mut head = [0; 8];
    while sock.read_exact(&mut head).is_ok() {
        let word = |b: &[u8]| u32::from_ne_bytes(b[..4].try_into().unwrap());
        let (object, what) = (word(&head), word(&head[4..]));
        let mut args = vec![0; (what >> 16) as usize - 8];
        sock.read_exact(&mut args).unwrap();
        let last = |n: usize| word(&args[args.len() - 4 * n..]);
        let of = are.get(&object).cloned().unwrap_or_default();
        match (&*of, what & 0xffff) {
            ("wl_display", 0) => {
                // (In one piece, as a compositor's buffer goes out: whoever has read the
                // first may be gone before a second one is written.)
                sock.write_all(&[bytes(last(1), 0, &[0]), bytes(1, 1, &[last(1)])].concat()).unwrap();
            }
            ("wl_display", 1) => {
                are.insert(last(1), "wl_registry".into());
                for (i, (name, version)) in globals.iter().enumerate() {
                    event(last(1), 0, &[&[i as u32][..], &text(name), &[*version]].concat()).unwrap();
                }
            }
            ("wl_registry", 0) => {
                are.insert(last(1), globals[word(&args) as usize].0.into());
            }
            ("wl_compositor", 0) => {
                are.insert(last(1), "wl_surface".into());
            }
            ("zxdg_exporter_v2", 1) => {
                assert_eq!(are[&last(1)], "wl_surface");
                are.insert(last(2), "zxdg_exported_v2".into());
                event(last(2), 0, &text("a window's name")).unwrap();
                tell.send("exported".into()).unwrap();
            }
            ("zxdg_exporter_v2" | "zxdg_exported_v2", 0) => {
                event(1, 1, &[object]).unwrap();
                are.remove(&object);
                tell.send(format!("{of} destroyed")).unwrap();
            }
            other => panic!("{other:?}"),
        }
    }
    let _ = tell.send("gone".into());
}

struct Client;

impl Dispatch<WlRegistry, GlobalListContents> for Client {
    fn event(_: &mut Client, _: &WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Client>) {}
}
impl Dispatch<WlCompositor, ()> for Client {
    fn event(_: &mut Client, _: &WlCompositor, _: wl_compositor::Event, _: &(), _: &Connection, _: &QueueHandle<Client>) {}
}
impl Dispatch<WlSurface, ()> for Client {
    fn event(_: &mut Client, _: &WlSurface, _: wl_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Client>) {}
}

/// A client with one surface, as winit is one; `f` gets the two pointers winit gives.
fn with_window(globals: &'static [(&'static str, u32)], f: impl FnOnce(*mut std::ffi::c_void, *mut std::ffi::c_void, &Receiver<String>)) {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let (tell, told) = channel();
    let serves = std::thread::spawn(move || compositor(theirs, globals, tell));
    let Ok(wayland) = Connection::from_socket(ours) else {
        eprintln!("no libwayland-client here: skipped");
        return;
    };
    let (all, mut queue) = registry_queue_init::<Client>(&wayland).unwrap();
    let compositor: WlCompositor = all.bind(&queue.handle(), 1..=4, ()).unwrap();
    let surface = compositor.create_surface(&queue.handle(), ());
    queue.roundtrip(&mut Client).unwrap();
    f(wayland.backend().display_ptr().cast(), surface.id().as_ptr().cast(), &told);
    // The client's own queue has lost nothing by it.
    queue.roundtrip(&mut Client).unwrap();
    drop((surface, compositor, all, queue, wayland));
    serves.join().unwrap();
    assert_eq!(told.recv().as_deref(), Ok("gone"));
}

#[test]
fn a_window_has_a_name() {
    with_window(&[("wl_compositor", 4), ("zxdg_exporter_v2", 1)], |display, surface, told| {
        for _ in 0..3 {
            // SAFETY: the connection and the surface are open, on this thread.
            let known = unsafe { export(display, surface) }.expect("a name");
            assert_eq!(known.name, "a window's name");
            assert_eq!([told.recv().unwrap(), told.recv().unwrap()], ["exported", "zxdg_exporter_v2 destroyed"]);
            // Good for as long as it is kept.
            assert!(told.try_recv().is_err());
            drop(known);
            assert_eq!(told.recv().unwrap(), "zxdg_exported_v2 destroyed");
        }
    });
}

#[test]
fn a_desktop_that_names_no_windows() {
    with_window(&[("wl_compositor", 4)], |display, surface, _| {
        // SAFETY: as above.
        assert!(unsafe { export(display, surface) }.is_none());
    });
}
