//! The clipboard through Wayland's data-control protocol (KDE, wlroots compositors): the
//! newer `ext-data-control-v1` where offered, else `wlr-data-control-unstable-v1`. Both
//! have the same shape, so one body serves both (`backend!`). See `clip` for the rules.

use super::clip::{self, Cmd, Saved, Shared, Waker};
use std::sync::mpsc::Receiver;
use std::sync::Arc;

macro_rules! backend {
    ($name:ident, $global:literal, $client:path,
     $mgr_mod:ident :: $Mgr:ident, $dev_mod:ident :: $Dev:ident,
     $src_mod:ident :: $Src:ident, $off_mod:ident :: $Off:ident) => {
        pub mod $name {
            use super::*;
            use std::collections::HashMap;
            use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
            use std::time::Instant;
            use wayland_client::backend::ObjectId;
            use wayland_client::globals::{registry_queue_init, GlobalListContents};
            use wayland_client::protocol::{wl_registry, wl_seat};
            use wayland_client::{event_created_child, Connection, Dispatch, EventQueue, Proxy, QueueHandle};
            use $client::{$dev_mod, $mgr_mod, $off_mod, $src_mod};
            use $dev_mod::$Dev;
            use $mgr_mod::$Mgr;
            use $off_mod::$Off;
            use $src_mod::$Src;

            pub const GLOBAL: &str = $global;

            /// What one of our sources holds: the snippet, or the old content put back.
            enum Holds {
                Snippet(String),
                Old(Saved),
            }

            struct St {
                shared: Arc<Shared>,
                offers: HashMap<ObjectId, Vec<String>>,
                /// The clipboard's offer, when it is someone else's.
                selection: Option<$Off>,
                sources: HashMap<ObjectId, ($Src, Holds)>,
                /// Our source that is the clipboard now, if one is.
                current: Option<ObjectId>,
                /// What the clipboard held before our first paste, waiting to go back.
                saved: Option<Saved>,
            }

            impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for St {
                fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event,
                         _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
            }
            impl Dispatch<wl_seat::WlSeat, ()> for St {
                fn event(_: &mut Self, _: &wl_seat::WlSeat, _: wl_seat::Event, _: &(),
                         _: &Connection, _: &QueueHandle<Self>) {}
            }
            impl Dispatch<$Mgr, ()> for St {
                fn event(_: &mut Self, _: &$Mgr, _: $mgr_mod::Event, _: &(),
                         _: &Connection, _: &QueueHandle<Self>) {}
            }
            impl Dispatch<$Dev, ()> for St {
                fn event(st: &mut Self, _: &$Dev, ev: $dev_mod::Event, _: &(),
                         _: &Connection, _: &QueueHandle<Self>) {
                    match ev {
                        $dev_mod::Event::DataOffer { id } => {
                            st.offers.insert(id.id(), Vec::new());
                        }
                        $dev_mod::Event::Selection { id } => {
                            if let Some(old) = st.selection.take() {
                                st.offers.remove(&old.id());
                                old.destroy();
                            }
                            // our own source comes back as an offer too (it carries our
                            // mark): never read that one
                            if let Some(o) = id {
                                let ours = st
                                    .offers
                                    .get(&o.id())
                                    .is_some_and(|m| m.iter().any(|m| m == clip::OWN_MARK));
                                if ours {
                                    st.offers.remove(&o.id());
                                    o.destroy();
                                } else {
                                    st.selection = Some(o);
                                }
                            }
                        }
                        $dev_mod::Event::PrimarySelection { id: Some(o) } => {
                            st.offers.remove(&o.id());
                            o.destroy();
                        }
                        _ => {}
                    }
                }
                event_created_child!(St, $Dev, [
                    $dev_mod::EVT_DATA_OFFER_OPCODE => ($Off, ()),
                ]);
            }
            impl Dispatch<$Off, ()> for St {
                fn event(st: &mut Self, off: &$Off, ev: $off_mod::Event, _: &(),
                         _: &Connection, _: &QueueHandle<Self>) {
                    if let $off_mod::Event::Offer { mime_type } = ev {
                        if let Some(v) = st.offers.get_mut(&off.id()) {
                            v.push(mime_type);
                        }
                    }
                }
            }
            impl Dispatch<$Src, ()> for St {
                fn event(st: &mut Self, src: &$Src, ev: $src_mod::Event, _: &(),
                         _: &Connection, _: &QueueHandle<Self>) {
                    match ev {
                        $src_mod::Event::Send { mime_type, fd } => {
                            let mut paste = false;
                            let bytes = match st.sources.get(&src.id()) {
                                Some((_, Holds::Snippet(text))) => {
                                    let b = clip::snippet_bytes(text, &mime_type);
                                    if b.is_some() && mime_type != clip::SECRET_HINT {
                                        paste = st.shared.was_read();
                                    }
                                    b
                                }
                                Some((_, Holds::Old(saved))) => saved
                                    .iter()
                                    .find(|(m, _)| *m == mime_type)
                                    .map(|(_, b)| b.clone()),
                                None => None,
                            };
                            if let Some(b) = bytes {
                                clip::write_pipe(fd, b, paste.then(|| st.shared.clone()));
                            }
                        }
                        $src_mod::Event::Cancelled => {
                            let id = src.id();
                            if st.current.as_ref() == Some(&id) {
                                // someone copied something: that stays, ours is out of date
                                st.current = None;
                                st.saved = None;
                            }
                            if let Some((s, _)) = st.sources.remove(&id) {
                                s.destroy();
                            }
                        }
                        _ => {}
                    }
                }
            }

            struct Run {
                conn: Connection,
                queue: EventQueue<St>,
                qh: QueueHandle<St>,
                mgr: $Mgr,
                dev: $Dev,
                st: St,
            }

            impl Run {
                fn flush(&mut self) {
                    let _ = self.queue.dispatch_pending(&mut self.st);
                    let _ = self.conn.flush();
                }

                /// Read what the clipboard holds now, every format worth keeping.
                fn save(&mut self) -> Saved {
                    let Some(off) = self.st.selection.clone() else { return Vec::new() };
                    let mimes = self.st.offers.get(&off.id()).cloned().unwrap_or_default();
                    let deadline = Instant::now() + clip::SAVE_TIME;
                    let mut out: Saved = Vec::new();
                    let mut total = 0usize;
                    for m in mimes.into_iter().filter(|m| clip::keep_type(m)) {
                        let mut fds = [0i32; 2];
                        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
                            break;
                        }
                        let (r, w) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
                        off.receive(m.clone(), w.as_fd());
                        drop(w);
                        let _ = self.conn.flush();
                        match clip::read_pipe(r, deadline, clip::SAVE_CAP - total) {
                            Some(b) => {
                                total += b.len();
                                out.push((m, b));
                            }
                            None => super::super::log(&format!("clipboard: could not keep {m}")),
                        }
                    }
                    out
                }

                fn own(&mut self, holds: Holds) {
                    let src = self.mgr.create_data_source(&self.qh, ());
                    src.offer(clip::OWN_MARK.to_string());
                    match &holds {
                        Holds::Snippet(_) => {
                            for t in clip::offered_types() {
                                src.offer(t.to_string());
                            }
                        }
                        Holds::Old(saved) => {
                            for (m, _) in saved {
                                src.offer(m.clone());
                            }
                        }
                    }
                    self.dev.set_selection(Some(&src));
                    let id = src.id();
                    self.st.current = Some(id.clone());
                    self.st.sources.insert(id, (src, holds));
                    if let Some(old) = self.st.selection.take() {
                        self.st.offers.remove(&old.id());
                        old.destroy();
                    }
                    self.flush();
                }

                fn put(&mut self, text: String) -> bool {
                    let ours = self
                        .st
                        .current
                        .as_ref()
                        .and_then(|id| self.st.sources.get(id))
                        .map(|(_, h)| match h {
                            Holds::Snippet(_) => None,
                            Holds::Old(saved) => Some(saved.clone()),
                        });
                    match ours {
                        // a paste still waiting for its restore: keep what was saved
                        Some(None) => {}
                        // the old content, already put back by us
                        Some(Some(saved)) => self.st.saved = Some(saved),
                        None => {
                            let saved = self.save();
                            super::super::log(&format!(
                                "clipboard: kept {} format(s), {} bytes",
                                saved.len(),
                                saved.iter().map(|(_, b)| b.len()).sum::<usize>()
                            ));
                            self.st.saved = Some(saved);
                        }
                    }
                    self.own(Holds::Snippet(text));
                    self.st.shared.offered();
                    true
                }

                fn restore(&mut self) {
                    let snippet_on = self
                        .st
                        .current
                        .as_ref()
                        .and_then(|id| self.st.sources.get(id))
                        .is_some_and(|(_, h)| matches!(h, Holds::Snippet(_)));
                    let Some(saved) = self.st.saved.take() else { return };
                    *self.st.shared.times.lock().unwrap() = clip::Times::default();
                    if !snippet_on {
                        super::super::log("clipboard: something new was copied meanwhile, it stays");
                        return;
                    }
                    super::super::log(&format!("clipboard: put back {} format(s)", saved.len()));
                    if saved.is_empty() {
                        self.dev.set_selection(None);
                        self.st.current = None;
                        self.flush();
                    } else {
                        self.own(Holds::Old(saved));
                    }
                }
            }

            pub fn start(shared: Arc<Shared>, rx: Receiver<Cmd>, wake: Waker) -> Result<(), String> {
                let conn = Connection::connect_to_env().map_err(|e| e.to_string())?;
                let (globals, queue) = registry_queue_init::<St>(&conn).map_err(|e| e.to_string())?;
                let qh = queue.handle();
                let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=8, ()).map_err(|e| e.to_string())?;
                let mgr: $Mgr = globals.bind(&qh, 1..=1, ()).map_err(|e| e.to_string())?;
                let dev = mgr.get_data_device(&seat, &qh, ());
                let st = St {
                    shared,
                    offers: HashMap::new(),
                    selection: None,
                    sources: HashMap::new(),
                    current: None,
                    saved: None,
                };
                let mut run = Run { conn, queue, qh, mgr, dev, st };
                run.queue.roundtrip(&mut run.st).map_err(|e| e.to_string())?;
                std::thread::Builder::new()
                    .name("clipboard".into())
                    .spawn(move || loop {
                        run.flush();
                        let due = clip::restore_due(&run.st.shared.times.lock().unwrap());
                        let due = if run.st.saved.is_some() { due } else { None };
                        if due.is_some_and(|d| d <= Instant::now()) {
                            run.restore();
                            continue;
                        }
                        let timeout = due.map_or(-1, |d| {
                            d.saturating_duration_since(Instant::now()).as_millis().max(1) as i32
                        });
                        let Some(guard) = run.queue.prepare_read() else { continue };
                        let mut fds = [
                            libc::pollfd { fd: guard.connection_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 },
                            libc::pollfd { fd: wake.0, events: libc::POLLIN, revents: 0 },
                        ];
                        let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout.min(1000)) };
                        if n > 0 && fds[0].revents & libc::POLLIN != 0 {
                            if guard.read().is_err() {
                                super::super::log("clipboard: the Wayland connection closed");
                                return;
                            }
                        } else {
                            drop(guard);
                        }
                        if fds[1].revents != 0 {
                            wake.drain();
                        }
                        let _ = run.queue.dispatch_pending(&mut run.st);
                        for cmd in clip::recv_all(&rx) {
                            match cmd {
                                Cmd::Put(text, reply) => {
                                    let ok = run.put(text);
                                    let _ = reply.send(ok);
                                }
                                Cmd::Restore(reply) => {
                                    run.restore();
                                    let _ = reply.send(());
                                }
                            }
                        }
                    })
                    .map_err(|e| e.to_string())?;
                Ok(())
            }
        }
    };
}

backend!(ext, "ext_data_control_manager_v1", wayland_protocols::ext::data_control::v1::client,
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_device_v1::ExtDataControlDeviceV1,
    ext_data_control_source_v1::ExtDataControlSourceV1,
    ext_data_control_offer_v1::ExtDataControlOfferV1);

backend!(wlr, "zwlr_data_control_manager_v1", wayland_protocols_wlr::data_control::v1::client,
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
    zwlr_data_control_source_v1::ZwlrDataControlSourceV1,
    zwlr_data_control_offer_v1::ZwlrDataControlOfferV1);

/// Which data-control protocols the compositor offers.
fn offered() -> Result<Vec<String>, String> {
    use wayland_client::globals::{registry_queue_init, GlobalListContents};
    use wayland_client::protocol::wl_registry;
    use wayland_client::{Connection, Dispatch, QueueHandle};
    struct Probe;
    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Probe {
        fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event,
                 _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }
    let conn = Connection::connect_to_env().map_err(|e| e.to_string())?;
    let (globals, _queue) = registry_queue_init::<Probe>(&conn).map_err(|e| e.to_string())?;
    Ok(globals.contents().with_list(|l| l.iter().map(|g| g.interface.clone()).collect()))
}

pub fn start(shared: Arc<Shared>, rx: Receiver<Cmd>, wake: Waker) -> Result<&'static str, String> {
    let have = offered()?;
    if have.iter().any(|g| g == ext::GLOBAL) {
        ext::start(shared, rx, wake)?;
        return Ok("Wayland ext-data-control");
    }
    if have.iter().any(|g| g == wlr::GLOBAL) {
        wlr::start(shared, rx, wake)?;
        return Ok("Wayland wlr-data-control");
    }
    Err("the compositor offers no data-control protocol".into())
}
