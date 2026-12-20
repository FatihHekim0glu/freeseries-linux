//! owned by WP14: StatusNotifierItem: the tray icon and its tooltip (`DesktopSink::tooltip`).
//!
//! An `org.kde.StatusNotifierItem` (signatures from `/usr/share/dbus-1/interfaces/kf6_org.kde.StatusNotifierItem.xml`)
//! plus `com.canonical.dbusmenu` (`menu.rs`), exported with dbus-crossroads and registered with
//! `org.kde.StatusNotifierWatcher` (plan §11.3).
//!
//! * `ItemIsMenu=false`: a left click is `Activate` (open or raise the UI), the right click shows the
//!   dbusmenu at `Menu`.
//! * KDE calls `ProvideXdgActivationToken(token)` just before `Activate`; the token is kept for the launch
//!   or the raise of the UI.
//! * Hosts re-read properties after the `New*` signals; nothing here emits `PropertiesChanged`.
//! * It re-registers whenever the watcher's name gets a new owner, so it survives a plasmashell or kded6
//!   restart. KDE's watcher answers `IsStatusNotifierHostRegistered=true` even with no host (pre-work
//!   correction 3), so only the watcher's absence at start means "nobody can see the tray": then the UI
//!   is opened at start (`ui_launch::tray_verdict`).

use std::cell::RefCell;

use ::dbus::Message;
use dbus_crossroads::{Crossroads, IfaceBuilder, IfaceToken};
use serde_json::{Value, json};

use super::conn::{Conn, conn, err_text, mcall, request_name, signal};
use super::menu::{self, Change, Menu, TrayItem};
use crate::paths::Instance;

pub const ITEM_PATH: &str = "/StatusNotifierItem";
pub const ITEM_IFACE: &str = "org.kde.StatusNotifierItem";
pub const WATCHER: &str = "org.kde.StatusNotifierWatcher";
pub const WATCHER_PATH: &str = "/StatusNotifierWatcher";
/// The icon's name in the theme (`packaging/icons`).
pub const ICON: &str = "dev.freeseries.app";

type Pixmaps = Vec<(i32, i32, Vec<u8>)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Active,
    NeedsAttention,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Active => "Active",
            Status::NeedsAttention => "NeedsAttention",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ItemAction {
    Activate,
    SecondaryActivate,
    Scroll(i32, String),
    Token(String),
}

/// The object's data, owned by crossroads at `ITEM_PATH`; `after_dispatch` reads `actions` afterwards.
pub struct Item {
    pub id: String,
    pub title: String,
    pub icon: String,
    /// KDE extension: where to look for `icon` before the theme (dev builds, uninstalled icons).
    pub icon_theme_path: String,
    pub menu_path: &'static str,
    pub status: Status,
    pub tip_title: String,
    /// Plain text, or a small HTML subset when it has several lines (see `tooltip_body`).
    pub tip_body: String,
    pub actions: Vec<ItemAction>,
}

/// Several problem lines become `<br/>`-joined, HTML-escaped rich text (Plasma renders SNI tooltip
/// descriptions as rich text when they look like it); one line stays plain.
pub fn tooltip_body(lines: &[String]) -> String {
    if lines.len() <= 1 {
        return lines.first().cloned().unwrap_or_default();
    }
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    lines
        .iter()
        .map(|l| esc(l))
        .collect::<Vec<_>>()
        .join("<br/>")
}

/// `DesktopSink::tooltip` lines to (title, body, status): the first line is the title ("FreeSeries"), the
/// rest are the problems, and any problem asks for attention.
pub fn tooltip_parts(product: &str, lines: &[String]) -> (String, String, Status) {
    match lines.split_first() {
        None => (product.to_string(), String::new(), Status::Active),
        Some((title, [])) => (title.clone(), String::new(), Status::Active),
        Some((title, problems)) => (
            title.clone(),
            tooltip_body(problems),
            Status::NeedsAttention,
        ),
    }
}

pub fn register_iface(cr: &mut Crossroads) -> IfaceToken<Item> {
    cr.register(ITEM_IFACE, |b: &mut IfaceBuilder<Item>| {
        b.property("Category")
            .get(|_, _| Ok("ApplicationStatus".to_string()))
            .emits_changed_false();
        b.property("Id")
            .get(|_, i| Ok(i.id.clone()))
            .emits_changed_const();
        b.property("Title")
            .get(|_, i| Ok(i.title.clone()))
            .emits_changed_false();
        b.property("Status")
            .get(|_, i| Ok(i.status.as_str().to_string()))
            .emits_changed_false();
        b.property("WindowId")
            .get(|_, _| Ok(0i32))
            .emits_changed_false();
        b.property("IconThemePath")
            .get(|_, i| Ok(i.icon_theme_path.clone()))
            .emits_changed_false();
        b.property("Menu")
            .get(|_, i| Ok(::dbus::Path::from(i.menu_path)))
            .emits_changed_const();
        b.property("ItemIsMenu")
            .get(|_, _| Ok(false))
            .emits_changed_const();
        b.property("IconName")
            .get(|_, i| Ok(i.icon.clone()))
            .emits_changed_false();
        b.property("IconPixmap")
            .get(|_, _| Ok(Pixmaps::new()))
            .emits_changed_false();
        b.property("OverlayIconName")
            .get(|_, _| Ok(String::new()))
            .emits_changed_false();
        b.property("OverlayIconPixmap")
            .get(|_, _| Ok(Pixmaps::new()))
            .emits_changed_false();
        b.property("AttentionIconName")
            .get(|_, i| Ok(i.icon.clone()))
            .emits_changed_false();
        b.property("AttentionIconPixmap")
            .get(|_, _| Ok(Pixmaps::new()))
            .emits_changed_false();
        b.property("AttentionMovieName")
            .get(|_, _| Ok(String::new()))
            .emits_changed_false();
        b.property("ToolTip")
            .get(|_, i| {
                Ok((
                    i.icon.clone(),
                    Pixmaps::new(),
                    i.tip_title.clone(),
                    i.tip_body.clone(),
                ))
            })
            .emits_changed_false();

        b.method(
            "Activate",
            ("x", "y"),
            (),
            |_, i: &mut Item, (_x, _y): (i32, i32)| {
                i.actions.push(ItemAction::Activate);
                Ok(())
            },
        );
        b.method(
            "SecondaryActivate",
            ("x", "y"),
            (),
            |_, i: &mut Item, (_x, _y): (i32, i32)| {
                i.actions.push(ItemAction::SecondaryActivate);
                Ok(())
            },
        );
        // The host shows our dbusmenu itself; nothing to do.
        b.method(
            "ContextMenu",
            ("x", "y"),
            (),
            |_, _: &mut Item, (_x, _y): (i32, i32)| Ok(()),
        );
        b.method(
            "Scroll",
            ("delta", "orientation"),
            (),
            |_, i: &mut Item, (d, o): (i32, String)| {
                i.actions.push(ItemAction::Scroll(d, o));
                Ok(())
            },
        );
        b.method(
            "ProvideXdgActivationToken",
            ("token",),
            (),
            |_, i: &mut Item, (t,): (String,)| {
                i.actions.push(ItemAction::Token(t));
                Ok(())
            },
        );

        for name in [
            "NewTitle",
            "NewIcon",
            "NewAttentionIcon",
            "NewOverlayIcon",
            "NewMenu",
            "NewToolTip",
        ] {
            b.signal::<(), _>(name, ());
        }
        b.signal::<(String,), _>("NewStatus", ("status",));
    })
}

/// `NewToolTip`, `NewIcon`, ... (no arguments).
pub fn changed(member: &str) -> Message {
    signal(ITEM_PATH, ITEM_IFACE, member)
}

pub fn new_status(s: Status) -> Message {
    signal(ITEM_PATH, ITEM_IFACE, "NewStatus").append1(s.as_str())
}

/// The bus name we take: `org.kde.StatusNotifierItem-<pid>-<n>` (spec form).
pub fn service_name(pid: u32, n: u32) -> String {
    format!("org.kde.StatusNotifierItem-{pid}-{n}")
}

pub fn register_with_watcher(service: &str) -> Message {
    mcall(WATCHER, WATCHER_PATH, WATCHER, "RegisterStatusNotifierItem").append1(service)
}

/// "FreeSeries", or "FreeSeries dev" for the development instance running next to the installed one.
pub fn product(instance: Instance) -> &'static str {
    if instance.is_dev() {
        "FreeSeries dev"
    } else {
        "FreeSeries"
    }
}

type PickHandler = Box<dyn FnMut(&str) -> bool>;

struct Tray {
    product: &'static str,
    service: String,
    /// The first answer about the watcher has been given to `ui_launch`.
    verdict: bool,
    /// The XDG activation token KDE handed us just before `Activate`, for the next launch or raise.
    token: Option<String>,
    /// Takes a clicked menu key before it goes to the UI; true if it was handled in the daemon (Stage 2).
    pick: Option<PickHandler>,
}

thread_local! {
    static TRAY: RefCell<Option<Tray>> = const { RefCell::new(None) };
}

fn with_tray<R>(f: impl FnOnce(&mut Tray) -> R) -> Option<R> {
    TRAY.with(|t| t.borrow_mut().as_mut().map(f))
}

/// Exports the item and the menu, takes the SNI name, registers with the watcher and keeps doing so.
pub(super) fn start(conn: &Conn, instance: Instance) {
    let product = product(instance);
    let id = if instance.is_dev() {
        "freeseries-dev"
    } else {
        "freeseries"
    };
    let service = service_name(std::process::id(), 1);
    conn.with_crossroads(|cr| {
        let item_iface = register_iface(cr);
        let menu_iface = menu::register_iface(cr);
        let item = Item {
            id: id.into(),
            title: product.into(),
            icon: ICON.into(),
            icon_theme_path: std::env::var("FREESERIES_ICON_THEME_PATH").unwrap_or_default(),
            menu_path: menu::MENU_PATH,
            status: Status::Active,
            tip_title: product.into(),
            tip_body: String::new(),
            actions: Vec::new(),
        };
        cr.insert(ITEM_PATH, &[item_iface], item);
        cr.insert(menu::MENU_PATH, &[menu_iface], Menu::new(product));
    });
    TRAY.with(|t| {
        *t.borrow_mut() = Some(Tray {
            product,
            service: service.clone(),
            verdict: false,
            token: None,
            pick: None,
        })
    });

    // The match rule goes first: the bus handles our messages in order, so no owner change slips between
    // it and the registration below.
    conn.watch_owner(WATCHER, |_old, new| {
        if new.is_empty() {
            log::info!("tray: the StatusNotifierWatcher went away");
        } else {
            register();
        }
    });
    conn.call(request_name(&service), {
        let service = service.clone();
        move |r| match r.map(|m| m.read1::<u32>().unwrap_or(0)) {
            Ok(1) => register(),
            other => {
                log::warn!("tray: could not own {service}: {other:?}");
                verdict(false);
            }
        }
    });
}

/// `RegisterStatusNotifierItem`; again whenever the watcher is replaced.
fn register() {
    let (Some(conn), Some(service)) = (conn(), with_tray(|t| t.service.clone())) else {
        return;
    };
    conn.call(register_with_watcher(&service), |r| match r {
        Ok(_) => {
            log::info!("tray: registered with the watcher");
            verdict(true);
        }
        Err(e) => {
            log::info!(
                "tray: no watcher ({}); the window opens at start instead",
                err_text(&e)
            );
            verdict(false);
        }
    });
}

/// The first outcome decides how the UI starts: with a tray it starts hidden, without one it opens.
fn verdict(host: bool) {
    if with_tray(|t| !std::mem::replace(&mut t.verdict, true)).unwrap_or(false) {
        crate::ui_launch::tray_verdict(host);
    }
}

/// Runs the actions our exported objects were asked for. Called by `Conn::drain` after each method call.
pub(super) fn after_dispatch() {
    let Some(conn) = conn() else { return };
    let (actions, clicks) = conn.with_crossroads(|cr| {
        let actions = cr
            .data_mut::<Item>(&ITEM_PATH.into())
            .map(|i| std::mem::take(&mut i.actions))
            .unwrap_or_default();
        let clicks = cr
            .data_mut::<Menu>(&menu::MENU_PATH.into())
            .map(|m| std::mem::take(&mut m.clicked))
            .unwrap_or_default();
        (actions, clicks)
    });
    for a in actions {
        match a {
            ItemAction::Token(t) => {
                with_tray(|tray| tray.token = Some(t));
            }
            ItemAction::Activate => crate::ui_launch::open(None, take_token()),
            ItemAction::SecondaryActivate | ItemAction::Scroll(..) => {}
        }
    }
    for key in clicks {
        picked(&key);
    }
}

/// The activation token for the next launch or raise, once.
pub fn take_token() -> Option<String> {
    with_tray(|t| t.token.take()).flatten()
}

/// A menu entry was chosen: "Open" and "Quit" are ours, the rest belongs to whoever built the menu.
fn picked(key: &str) {
    match key {
        menu::OPEN => crate::ui_launch::open(None, take_token()),
        menu::QUIT => {
            // The exit hook in `ui_launch` tells the window (`quit`); the Windows quit sequence follows.
            if let Some(cx) = crate::daemon::try_cx() {
                cx.exit(crate::daemon::ExitReason::Quit);
            }
        }
        other => {
            let mut handler = with_tray(|t| t.pick.take()).flatten();
            let handled = handler.as_mut().is_some_and(|h| h(other));
            if let Some(h) = handler {
                with_tray(|t| {
                    t.pick.get_or_insert(h);
                });
            }
            if !handled {
                crate::ipc::emit("tray", &Value::String(other.to_string()));
            }
        }
    }
}

/// Stage 2 (`policy/tray.rs`): handles tray picks inside the daemon. Return true when the pick was
/// handled; otherwise it goes to the window as a `tray` event, as in Stage 1.
pub fn set_pick_handler(f: impl FnMut(&str) -> bool + 'static) {
    with_tray(|t| t.pick = Some(Box::new(f)));
}

/// Replaces the middle of the tray menu (`set_tray_menu`; Stage 2: `policy/tray.rs`). "Open FreeSeries"
/// stays on top and "Quit" at the bottom. Sends nothing when nothing changed.
pub fn set_menu(items: &[TrayItem]) {
    let (Some(conn), Some(product)) = (conn(), with_tray(|t| t.product)) else {
        return;
    };
    let sig = conn.with_crossroads(|cr| {
        let m = cr.data_mut::<Menu>(&menu::MENU_PATH.into())?;
        let change: Change = m.set(product, items);
        m.change_signal(&change)
    });
    if let Some(sig) = sig {
        conn.send(sig);
    }
}

/// `DesktopSink::tooltip`.
pub fn set_tooltip(lines: &[String]) {
    let (Some(conn), Some(product)) = (conn(), with_tray(|t| t.product)) else {
        return;
    };
    let (title, body, status) = tooltip_parts(product, lines);
    let (tip_changed, status_changed) = conn.with_crossroads(|cr| {
        let Some(item) = cr.data_mut::<Item>(&ITEM_PATH.into()) else {
            return (false, false);
        };
        let tip = item.tip_title != title || item.tip_body != body;
        let st = item.status != status;
        item.tip_title = title;
        item.tip_body = body;
        item.status = status;
        (tip, st)
    });
    if tip_changed {
        conn.send(changed("NewToolTip"));
    }
    if status_changed {
        conn.send(new_status(status));
    }
}

/// The tooltip, status and registration as the host sees them (`ctl tray_state`, tests).
pub fn state() -> Value {
    let Some(conn) = conn() else {
        return json!({ "tray": false });
    };
    let service = with_tray(|t| t.service.clone());
    conn.with_crossroads(|cr| {
        let item = cr.data_mut::<Item>(&ITEM_PATH.into()).map(
            |i| json!({ "title": i.tip_title, "body": i.tip_body, "status": i.status.as_str() }),
        );
        json!({ "tray": item.is_some(), "item": item, "service": service })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(l: &[&str]) -> Vec<String> {
        l.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn tooltip_is_the_name_then_the_problems() {
        assert_eq!(
            tooltip_parts("FreeSeries", &[]),
            ("FreeSeries".into(), String::new(), Status::Active)
        );
        assert_eq!(
            tooltip_parts("FreeSeries", &lines(&["FreeSeries"])),
            ("FreeSeries".into(), String::new(), Status::Active)
        );
        assert_eq!(
            tooltip_parts("FreeSeries", &lines(&["FreeSeries", "No sound: gone"])),
            (
                "FreeSeries".into(),
                "No sound: gone".into(),
                Status::NeedsAttention
            )
        );
        let (_, body, st) = tooltip_parts(
            "FreeSeries",
            &lines(&["FreeSeries", "No sound: <x> & y", "Mic off: z"]),
        );
        assert_eq!(body, "No sound: &lt;x&gt; &amp; y<br/>Mic off: z");
        assert_eq!(st, Status::NeedsAttention);
    }

    #[test]
    fn names() {
        assert_eq!(service_name(42, 1), "org.kde.StatusNotifierItem-42-1");
        assert_eq!(product(Instance::Release), "FreeSeries");
        assert_eq!(product(Instance::Dev), "FreeSeries dev");
    }
}
