//! The tray icon (StatusNotifierItem, through D-Bus): the same items as on Windows. KDE
//! shows it as it is; GNOME needs the AppIndicator extension. Without a tray, `snippets
//! settings` and the Snippets entry in the applications menu open the page.

use super::Msg;
use ksni::blocking::TrayMethods;
use std::sync::mpsc::Sender;

#[derive(Debug, Clone, Copy)]
pub enum Cmd {
    Pause,
    Settings,
    Reload,
    Quit,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Look {
    pub paused: bool,
    pub snippets: usize,
    pub written: u64,
    pub problem: bool,
}

struct T {
    look: Look,
    tx: Sender<Msg>,
}

impl T {
    fn send(&self, c: Cmd) {
        let _ = self.tx.send(Msg::Tray(c));
    }
}

fn argb(paused: bool) -> Vec<ksni::Icon> {
    [22u32, 32, 48]
        .iter()
        .filter_map(|&s| {
            let pm = super::paint::icon(s, paused)?;
            // premultiplied RGBA to plain ARGB, network order
            let mut data = Vec::with_capacity((s * s * 4) as usize);
            for p in pm.pixels() {
                let c = p.demultiply();
                data.extend_from_slice(&[c.alpha(), c.red(), c.green(), c.blue()]);
            }
            Some(ksni::Icon { width: s as i32, height: s as i32, data })
        })
        .collect()
}

impl ksni::Tray for T {
    const MENU_ON_ACTIVATE: bool = true;

    fn id(&self) -> String {
        "snippets".into()
    }

    fn title(&self) -> String {
        "Snippets".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        argb(self.look.paused)
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        let l = self.look;
        let text = if l.problem {
            "the settings file has a problem, the last good one is in use".to_string()
        } else if l.paused {
            "paused".to_string()
        } else {
            format!("{} ready, {} written", l.snippets, l.written)
        };
        ksni::ToolTip { title: "Snippets".into(), description: text, ..Default::default() }
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::StandardItem;
        let l = self.look;
        let title = format!(
            "Snippets {}, {} ready{}",
            env!("CARGO_PKG_VERSION"),
            l.snippets,
            if l.problem { " (settings file has a problem)" } else { "" }
        );
        vec![
            StandardItem { label: title, enabled: false, ..Default::default() }.into(),
            ksni::MenuItem::Separator,
            StandardItem {
                label: if l.paused { "Resume".into() } else { "Pause".into() },
                activate: Box::new(|t: &mut Self| t.send(Cmd::Pause)),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Settings...".into(),
                activate: Box::new(|t: &mut Self| t.send(Cmd::Settings)),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Read the settings again".into(),
                activate: Box::new(|t: &mut Self| t.send(Cmd::Reload)),
                ..Default::default()
            }
            .into(),
            ksni::MenuItem::Separator,
            StandardItem {
                label: "Quit".into(),
                activate: Box::new(|t: &mut Self| t.send(Cmd::Quit)),
                ..Default::default()
            }
            .into(),
        ]
    }
}

pub struct Tray(ksni::blocking::Handle<T>);

impl Tray {
    /// None when the desktop shows no tray (the page still opens from the menu entry).
    pub fn start(tx: Sender<Msg>) -> Option<Tray> {
        match (T { look: Look::default(), tx }).assume_sni_available(true).spawn() {
            Ok(h) => Some(Tray(h)),
            Err(e) => {
                super::log(&format!("tray: none ({e})"));
                None
            }
        }
    }

    pub fn update(&self, look: Look) {
        self.0.update(|t| {
            if t.look != look {
                t.look = look;
            }
        });
    }
}
