//! The viewer's window on Wayland by a name another program can use: the portal
//! puts its dialog over it (`xdg-foreign`). winit has no call for it, so it is
//! asked for over winit's own connection, on a queue of its own.

use std::ffi::c_void;

use wayland_client::backend::{Backend, ObjectId};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::xdg::foreign::zv2::client::zxdg_exported_v2::{self, ZxdgExportedV2};
use wayland_protocols::xdg::foreign::zv2::client::zxdg_exporter_v2::{self, ZxdgExporterV2};

/// The name is good for as long as this is kept (on the window's thread, and no
/// longer than the window).
pub struct Exported {
    pub name: String,
    object: ZxdgExportedV2,
    wayland: Connection,
}

impl Drop for Exported {
    fn drop(&mut self) {
        self.object.destroy();
        let _ = self.wayland.flush();
    }
}

#[derive(Default)]
struct Heard {
    name: String,
}

/// Name the window whose `wl_display` and `wl_surface` these are. None: this
/// desktop can't. It takes two answers of the desktop's, well under a millisecond.
///
/// # Safety
/// Both are winit's, of a window that is open, and this is its thread.
pub unsafe fn export(display: *mut c_void, surface: *mut c_void) -> Option<Exported> {
    // SAFETY: as above; `Exported` doesn't outlive them.
    let (backend, surface) = unsafe {
        (Backend::from_foreign_display(display.cast()), ObjectId::from_ptr(WlSurface::interface(), surface.cast()).ok()?)
    };
    let wayland = Connection::from_backend(backend);
    let surface = WlSurface::from_id(&wayland, surface).ok()?;
    let (globals, mut queue) = registry_queue_init::<Heard>(&wayland).ok()?;
    let exporter: ZxdgExporterV2 = globals.bind(&queue.handle(), 1..=1, ()).ok()?;
    let object = exporter.export_toplevel(&surface, &queue.handle(), ());
    exporter.destroy();
    let mut exported = Exported { name: String::new(), object, wayland };
    let mut heard = Heard::default();
    queue.roundtrip(&mut heard).ok()?;
    exported.name = heard.name;
    (!exported.name.is_empty()).then_some(exported)
}

impl Dispatch<ZxdgExportedV2, ()> for Heard {
    fn event(heard: &mut Heard, _: &ZxdgExportedV2, event: zxdg_exported_v2::Event, _: &(), _: &Connection, _: &QueueHandle<Heard>) {
        if let zxdg_exported_v2::Event::Handle { handle } = event {
            heard.name = handle;
        }
    }
}

impl Dispatch<ZxdgExporterV2, ()> for Heard {
    fn event(_: &mut Heard, _: &ZxdgExporterV2, _: zxdg_exporter_v2::Event, _: &(), _: &Connection, _: &QueueHandle<Heard>) {}
}

impl Dispatch<WlRegistry, GlobalListContents> for Heard {
    fn event(_: &mut Heard, _: &WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Heard>) {}
}
