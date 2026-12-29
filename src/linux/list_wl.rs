//! The list's window on Wayland desktops that offer layer-shell (KDE Plasma, wlroots
//! compositors such as Sway and Hyprland): an overlay surface, centred, that never takes
//! the keyboard (its keys keep coming from the kernel). Drawn at the output's scale, so it
//! stays sharp where Xwayland would blur it.

use super::list::{Back, Cmd};
use super::paint::Layout;
use super::Msg;
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

struct St {
    compositor: wl_compositor::WlCompositor,
    shm: wl_shm::WlShm,
    shell: zwlr_layer_shell_v1::ZwlrLayerShellV1,
    surface: Option<wl_surface::WlSurface>,
    layer: Option<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1>,
    configured: bool,
    /// The size asked of the compositor, in logical pixels.
    size: (u32, u32),
    /// The picture waiting for the surface to be configured, or shown last.
    frame: Option<(Vec<u8>, u32, u32, i32)>,
    scale: Arc<AtomicU32>,
    inside: Arc<AtomicBool>,
    layout: Arc<Mutex<(Layout, f32)>>,
    back: Sender<Msg>,
    at: (f64, f64),
}

impl St {
    fn on_panel(&self) -> bool {
        let (l, _) = self.layout.lock().map(|l| l.clone()).unwrap_or_default();
        let (x, y) = (self.at.0 as f32, self.at.1 as f32);
        let [px, py, pw, ph] = l.panel;
        x >= px && x < px + pw && y >= py && y < py + ph
    }

    fn hide(&mut self) {
        if let Some(l) = self.layer.take() {
            l.destroy();
        }
        if let Some(s) = self.surface.take() {
            s.destroy();
        }
        self.configured = false;
        self.frame = None;
        self.inside.store(false, Ordering::Relaxed);
    }

    fn show(&mut self, qh: &QueueHandle<St>, bgra: Vec<u8>, w: u32, h: u32, scale: i32) {
        let logical = (w / scale as u32, h / scale as u32);
        if self.surface.is_none() || self.size != logical {
            self.hide();
            let surface = self.compositor.create_surface(qh, ());
            let layer = self.shell.get_layer_surface(
                &surface,
                None,
                zwlr_layer_shell_v1::Layer::Overlay,
                "snippets".into(),
                qh,
                (),
            );
            layer.set_size(logical.0, logical.1);
            layer.set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::None);
            layer.set_exclusive_zone(-1);
            surface.commit();
            self.surface = Some(surface);
            self.layer = Some(layer);
            self.size = logical;
            self.configured = false;
        }
        self.frame = Some((bgra, w, h, scale));
        if self.configured {
            self.draw(qh);
        }
    }

    fn draw(&mut self, qh: &QueueHandle<St>) {
        let (Some(surface), Some((bgra, w, h, scale))) = (&self.surface, &self.frame) else { return };
        let fd = unsafe { libc::memfd_create(c"snippets-list".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return;
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let mut f = std::fs::File::from(fd);
        use std::io::Write;
        if f.write_all(bgra).is_err() {
            return;
        }
        let pool = self.shm.create_pool(f.as_fd(), bgra.len() as i32, qh, ());
        let buffer = pool.create_buffer(0, *w as i32, *h as i32, *w as i32 * 4, wl_shm::Format::Argb8888, qh, ());
        pool.destroy();
        surface.set_buffer_scale(*scale);
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, *w as i32, *h as i32);
        surface.commit();
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for St {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<wl_compositor::WlCompositor, ()> for St {
    fn event(_: &mut Self, _: &wl_compositor::WlCompositor, _: wl_compositor::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<wl_shm::WlShm, ()> for St {
    fn event(_: &mut Self, _: &wl_shm::WlShm, _: wl_shm::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<wl_shm_pool::WlShmPool, ()> for St {
    fn event(_: &mut Self, _: &wl_shm_pool::WlShmPool, _: wl_shm_pool::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<wl_buffer::WlBuffer, ()> for St {
    fn event(_: &mut Self, b: &wl_buffer::WlBuffer, e: wl_buffer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_buffer::Event::Release = e {
            b.destroy();
        }
    }
}
impl Dispatch<zwlr_layer_shell_v1::ZwlrLayerShellV1, ()> for St {
    fn event(_: &mut Self, _: &zwlr_layer_shell_v1::ZwlrLayerShellV1, _: zwlr_layer_shell_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<wl_surface::WlSurface, ()> for St {
    fn event(st: &mut Self, _: &wl_surface::WlSurface, e: wl_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_surface::Event::PreferredBufferScale { factor } = e {
            // the next frame is drawn at the output's scale
            st.scale.store((factor.clamp(1, 4) as f32).to_bits(), Ordering::Relaxed);
        }
    }
}
impl Dispatch<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, ()> for St {
    fn event(st: &mut Self, l: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, e: zwlr_layer_surface_v1::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        match e {
            zwlr_layer_surface_v1::Event::Configure { serial, .. } => {
                l.ack_configure(serial);
                st.configured = true;
                st.draw(qh);
            }
            zwlr_layer_surface_v1::Event::Closed => st.hide(),
            _ => {}
        }
    }
}
impl Dispatch<wl_seat::WlSeat, ()> for St {
    fn event(_: &mut Self, seat: &wl_seat::WlSeat, e: wl_seat::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities { capabilities: WEnum::Value(c) } = e {
            if c.contains(wl_seat::Capability::Pointer) {
                seat.get_pointer(qh, ());
            }
        }
    }
}
impl Dispatch<wl_pointer::WlPointer, ()> for St {
    fn event(st: &mut Self, _: &wl_pointer::WlPointer, e: wl_pointer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match e {
            wl_pointer::Event::Enter { surface, surface_x, surface_y, .. } => {
                if st.surface.as_ref().is_some_and(|s| s.id() == surface.id()) {
                    st.at = (surface_x, surface_y);
                    st.inside.store(st.on_panel(), Ordering::Relaxed);
                }
            }
            wl_pointer::Event::Leave { .. } => st.inside.store(false, Ordering::Relaxed),
            wl_pointer::Event::Motion { surface_x, surface_y, .. } => {
                st.at = (surface_x, surface_y);
                st.inside.store(st.on_panel(), Ordering::Relaxed);
            }
            wl_pointer::Event::Button { button, state: WEnum::Value(wl_pointer::ButtonState::Pressed), .. } => {
                if button == 0x110 && st.surface.is_some() {
                    let (l, _) = st.layout.lock().map(|l| l.clone()).unwrap_or_default();
                    let (x, y) = (st.at.0 as f32, st.at.1 as f32);
                    if let Some((i, _)) = l.rows.iter().find(|(_, [rx, ry, rw, rh])| x >= *rx && x < rx + rw && y >= *ry && y < ry + rh) {
                        let _ = st.back.send(Msg::List(Back::Chose(*i)));
                    }
                }
            }
            wl_pointer::Event::Axis { axis: WEnum::Value(wl_pointer::Axis::VerticalScroll), value, .. }
                if st.surface.is_some() && value != 0.0 =>
            {
                let _ = st.back.send(Msg::List(Back::Wheel(if value < 0.0 { 1 } else { -1 })));
            }
            _ => {}
        }
    }
}

/// Is layer-shell offered here?
pub fn offered() -> bool {
    struct P;
    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for P {
        fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }
    let Ok(conn) = Connection::connect_to_env() else { return false };
    let Ok((globals, _q)) = registry_queue_init::<P>(&conn) else { return false };
    globals.contents().with_list(|l| l.iter().any(|g| g.interface == "zwlr_layer_shell_v1"))
}

pub fn start(
    rx: Receiver<Cmd>,
    wake: super::clip::Waker,
    back: Sender<Msg>,
    inside: Arc<AtomicBool>,
    layout: Arc<Mutex<(Layout, f32)>>,
    scale: Arc<AtomicU32>,
) -> Result<(), String> {
    let e = |e: &dyn std::fmt::Display| e.to_string();
    let conn = Connection::connect_to_env().map_err(|x| e(&x))?;
    let (globals, mut queue) = registry_queue_init::<St>(&conn).map_err(|x| e(&x))?;
    let qh = queue.handle();
    let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 4..=6, ()).map_err(|x| e(&x))?;
    let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).map_err(|x| e(&x))?;
    let shell: zwlr_layer_shell_v1::ZwlrLayerShellV1 = globals.bind(&qh, 1..=4, ()).map_err(|x| e(&x))?;
    let _seat: wl_seat::WlSeat = globals.bind(&qh, 1..=8, ()).map_err(|x| e(&x))?;
    let mut st = St {
        compositor,
        shm,
        shell,
        surface: None,
        layer: None,
        configured: false,
        size: (0, 0),
        frame: None,
        scale,
        inside,
        layout,
        back,
        at: (0.0, 0.0),
    };
    queue.roundtrip(&mut st).map_err(|x| e(&x))?;
    std::thread::Builder::new()
        .name("list".into())
        .spawn(move || {
            use std::os::fd::AsRawFd;
            loop {
                loop {
                    match rx.try_recv() {
                        Ok(Cmd::Show { bgra, w, h, scale, .. }) => st.show(&qh, bgra, w, h, scale.round().max(1.0) as i32),
                        Ok(Cmd::Hide) => st.hide(),
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                    }
                }
                if let Err(err) = queue.dispatch_pending(&mut st) {
                    super::log(&format!("list: Wayland error ({err}; {:?})", conn.protocol_error()));
                    return;
                }
                let _ = conn.flush();
                let Some(guard) = queue.prepare_read() else { continue };
                let mut p = [
                    libc::pollfd { fd: guard.connection_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 },
                    libc::pollfd { fd: wake.0, events: libc::POLLIN, revents: 0 },
                ];
                unsafe { libc::poll(p.as_mut_ptr(), 2, -1) };
                if p[1].revents != 0 {
                    wake.drain();
                }
                if p[0].revents & libc::POLLIN != 0 {
                    if let Err(err) = guard.read() {
                        super::log(&format!(
                            "list: the Wayland connection closed ({err}; {:?})",
                            conn.protocol_error()
                        ));
                        return;
                    }
                } else {
                    drop(guard);
                }
                let _ = queue.dispatch_pending(&mut st);
            }
        })
        .map_err(|x| e(&x))?;
    Ok(())
}
