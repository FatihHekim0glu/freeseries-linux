//! XDG activation on Wayland (xdg_activation_v1), applied to the window that already exists.
//! winit 0.30 can only hand a token to a window while it is being created, but a raise comes later: the daemon
//! forwards the launcher's token (`XDG_ACTIVATION_TOKEN` of the second copy) and the compositor only gives focus on
//! one. So a second client object talks to the same `wl_display` (wayland-backend's foreign display), binds the
//! global, sends `activate(token, surface)` and drops its proxies again. Nothing stays: no queue, no thread, no timer.
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_registry::WlRegistry, wl_surface::WlSurface};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::{self, XdgActivationV1};

struct Nop;
impl Dispatch<WlRegistry, GlobalListContents> for Nop {
    fn event(_: &mut Self, _: &WlRegistry, _: <WlRegistry as Proxy>::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<XdgActivationV1, ()> for Nop {
    fn event(_: &mut Self, _: &XdgActivationV1, _: xdg_activation_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

/// Asks the compositor to focus `w` with `token`. `false`: not Wayland, no such global, or the request failed
/// (the caller falls back to `focus_window` and a request for attention).
pub fn activate(w: &slint::winit_030::winit::window::Window, token: &str) -> bool {
    let (Ok(d), Ok(s)) = (w.display_handle(), w.window_handle()) else { return false };
    let (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(s)) = (d.as_raw(), s.as_raw()) else { return false };
    // SAFETY: both pointers are winit's live wl_display and wl_surface; the window outlives this call, and a
    // foreign backend does not close the display when it is dropped.
    let done = (|| unsafe {
        let conn = Connection::from_backend(Backend::from_foreign_display(d.display.as_ptr().cast()));
        let (globals, mut queue) = registry_queue_init::<Nop>(&conn).ok()?;
        let qh = queue.handle();
        let act: XdgActivationV1 = globals.bind(&qh, 1..=1, ()).ok()?;
        let surface = WlSurface::from_id(&conn, ObjectId::from_ptr(WlSurface::interface(), s.surface.as_ptr().cast()).ok()?).ok()?;
        act.activate(token.to_string(), &surface);
        act.destroy();
        queue.roundtrip(&mut Nop).ok()?;
        Some(())
    })();
    done.is_some()
}
