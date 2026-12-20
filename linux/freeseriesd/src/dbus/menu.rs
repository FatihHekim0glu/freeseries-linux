//! owned by WP14: com.canonical.dbusmenu: the tray menu (`set_tray_menu`).
//! The tray's right-click menu as `com.canonical.dbusmenu` (protocol version 3).
//!
//! The model is the Windows one: "Open FreeSeries" on top, the UI's `TrayItem` tree (Stage 1,
//! `set_tray_menu`) or `policy/tray.rs` (Stage 2) in the middle, "Quit" at the bottom.
//!
//! * Item ids are stable per `TrayItem.id`, so a click on a menu the host built from an older
//!   revision still maps to the right action.
//! * Diffed: an identical tree sends nothing, a tree with the same shape sends
//!   `ItemsPropertiesUpdated` for the changed items only, anything else bumps the revision and sends
//!   `LayoutUpdated(revision, 0)`.
//! * Replies are written straight from the model into the message (no intermediate PropMap trees).

use super::conn::signal;
use ::dbus::Message;
use ::dbus::arg::{Append, Arg, ArgType, IterAppend, PropMap, RefArg, Variant};
use ::dbus::strings::Signature;
use dbus_crossroads::{Crossroads, IfaceBuilder, IfaceToken, MethodErr};

pub const MENU_PATH: &str = "/MenuBar";
pub const MENU_IFACE: &str = "com.canonical.dbusmenu";

/// One entry as the UI sends it (`app/src/tray.ts` `TrayItem`, byte-compatible JSON).
#[derive(serde::Deserialize, Clone, Debug, PartialEq)]
pub struct TrayItem {
    pub id: String,
    /// "-" is a separator.
    pub label: String,
    #[serde(default)]
    pub checked: Option<bool>,
    #[serde(default)]
    pub items: Option<Vec<TrayItem>>,
}

#[derive(Clone, Debug, PartialEq)]
struct Node {
    id: i32,
    key: String,
    /// Already escaped for dbusmenu (`_` doubled: a single one marks a mnemonic).
    label: String,
    sep: bool,
    toggle: Option<bool>,
    submenu: bool,
    children: Vec<i32>,
}

impl Node {
    fn same_shape(&self, o: &Node) -> bool {
        self.id == o.id
            && self.sep == o.sep
            && self.submenu == o.submenu
            && self.children == o.children
            && self.toggle.is_some() == o.toggle.is_some()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Change {
    None,
    /// Same shape; these ids changed label or check state.
    Props(Vec<i32>),
    Layout,
}

#[derive(Clone, Copy)]
enum Prop<'a> {
    Str(&'a str),
    Int(i32),
}

impl Prop<'_> {
    fn append_variant(self, ia: &mut IterAppend) {
        match self {
            Prop::Str(s) => ia.append(Variant(s)),
            Prop::Int(i) => ia.append(Variant(i)),
        }
    }
}

pub struct Menu {
    nodes: Vec<Node>,
    ids: Vec<(String, i32)>,
    next_id: i32,
    pub revision: u32,
    /// Keys of clicked items, drained by the loop after dispatch.
    pub clicked: Vec<String>,
}

pub const OPEN: &str = "open";
pub const QUIT: &str = "quit";

impl Menu {
    pub fn new(product: &str) -> Menu {
        let mut m = Menu {
            nodes: Vec::new(),
            ids: Vec::new(),
            next_id: 1,
            revision: 0,
            clicked: Vec::new(),
        };
        m.set(product, &[]);
        m.revision = 1;
        m
    }

    fn id_for(&mut self, key: &str) -> i32 {
        if let Some((_, id)) = self.ids.iter().find(|(k, _)| k == key) {
            return *id;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.ids.push((key.to_string(), id));
        id
    }

    #[allow(clippy::too_many_arguments)]
    fn push(
        &mut self,
        out: &mut Vec<Node>,
        parent: usize,
        key: String,
        label: &str,
        sep: bool,
        toggle: Option<bool>,
        submenu: bool,
    ) -> usize {
        // Keys are unique in tray.ts; guard anyway so two nodes never share an id.
        let mut key = key;
        while out.iter().any(|n| n.key == key) {
            key.push('#');
        }
        let id = self.id_for(&key);
        out.push(Node {
            id,
            key,
            label: label.replace('_', "__"),
            sep,
            toggle,
            submenu,
            children: Vec::new(),
        });
        let ix = out.len() - 1;
        out[parent].children.push(id);
        ix
    }

    fn push_items(&mut self, out: &mut Vec<Node>, parent: usize, items: &[TrayItem]) {
        for (n, it) in items.iter().enumerate() {
            if it.label == "-" {
                let key = format!("-{}/{n}", out[parent].key);
                self.push(out, parent, key, "", true, None, false);
            } else if let Some(sub) = &it.items {
                let ix = self.push(out, parent, it.id.clone(), &it.label, false, None, true);
                self.push_items(out, ix, sub);
            } else {
                self.push(
                    out,
                    parent,
                    it.id.clone(),
                    &it.label,
                    false,
                    it.checked,
                    false,
                );
            }
        }
    }

    /// Replaces the UI's part of the menu and says what the host must be told.
    pub fn set(&mut self, product: &str, items: &[TrayItem]) -> Change {
        let mut out = vec![Node {
            id: 0,
            key: String::new(),
            label: String::new(),
            sep: false,
            toggle: None,
            submenu: true,
            children: Vec::new(),
        }];
        self.push(
            &mut out,
            0,
            OPEN.into(),
            &format!("Open {product}"),
            false,
            None,
            false,
        );
        if !items.is_empty() {
            self.push(&mut out, 0, "-open".into(), "", true, None, false);
            self.push_items(&mut out, 0, items);
        }
        self.push(&mut out, 0, "-quit".into(), "", true, None, false);
        self.push(
            &mut out,
            0,
            QUIT.into(),
            "Quit (stops audio processing)",
            false,
            None,
            false,
        );

        let change = if out.len() != self.nodes.len()
            || out.iter().zip(&self.nodes).any(|(a, b)| !a.same_shape(b))
        {
            self.revision += 1;
            Change::Layout
        } else {
            let changed: Vec<i32> = out
                .iter()
                .zip(&self.nodes)
                .filter(|(a, b)| a != b)
                .map(|(a, _)| a.id)
                .collect();
            if changed.is_empty() {
                Change::None
            } else {
                Change::Props(changed)
            }
        };
        self.nodes = out;
        change
    }

    fn index(&self, id: i32) -> Option<usize> {
        self.nodes.iter().position(|n| n.id == id)
    }

    pub fn key_of(&self, id: i32) -> Option<&str> {
        self.index(id).map(|i| self.nodes[i].key.as_str())
    }

    /// Test helper: the id the host would use for a key.
    pub fn id_of(&self, key: &str) -> Option<i32> {
        self.nodes.iter().find(|n| n.key == key).map(|n| n.id)
    }

    /// The item's dbusmenu properties; defaults are left out, as the spec asks.
    fn props(&self, ix: usize) -> impl Iterator<Item = (&'static str, Prop<'_>)> {
        let n = &self.nodes[ix];
        let mut v: [Option<(&'static str, Prop<'_>)>; 5] = [None, None, None, None, None];
        if n.sep {
            v[0] = Some(("type", Prop::Str("separator")));
        } else if ix != 0 {
            v[1] = Some(("label", Prop::Str(&n.label)));
        }
        if n.submenu {
            v[2] = Some(("children-display", Prop::Str("submenu")));
        }
        if let Some(on) = n.toggle {
            v[3] = Some(("toggle-type", Prop::Str("checkmark")));
            v[4] = Some(("toggle-state", Prop::Int(on as i32)));
        }
        v.into_iter().flatten()
    }

    fn append_props(&self, ia: &mut IterAppend, ix: usize, filter: &[String]) {
        ia.append_dict(&Signature::from("s"), &Signature::from("v"), |d| {
            for (k, v) in self.props(ix) {
                if filter.is_empty() || filter.iter().any(|f| f == k) {
                    d.append_dict_entry(|e| {
                        e.append(k);
                        v.append_variant(e);
                    })
                }
            }
        });
    }

    fn append_layout(&self, ia: &mut IterAppend, ix: usize, depth: i32, filter: &[String]) {
        ia.append_struct(|s| {
            s.append(self.nodes[ix].id);
            self.append_props(s, ix, filter);
            s.append_array(&Signature::from("v"), |a| {
                if depth == 0 {
                    return;
                }
                for &child in &self.nodes[ix].children {
                    if let Some(c) = self.index(child) {
                        a.append_variant(&Signature::from("(ia{sv}av)"), |v| {
                            self.append_layout(v, c, if depth < 0 { -1 } else { depth - 1 }, filter)
                        });
                    }
                }
            });
        });
    }

    fn append_group(&self, ia: &mut IterAppend, ids: &[i32], filter: &[String]) {
        ia.append_array(&Signature::from("(ia{sv})"), |a| {
            let all: Vec<usize> = if ids.is_empty() {
                (0..self.nodes.len()).collect()
            } else {
                ids.iter().filter_map(|&id| self.index(id)).collect()
            };
            for ix in all {
                a.append_struct(|s| {
                    s.append(self.nodes[ix].id);
                    self.append_props(s, ix, filter);
                });
            }
        });
    }

    /// The signal for a `Change`, if any.
    pub fn change_signal(&self, change: &Change) -> Option<Message> {
        match change {
            Change::None => None,
            Change::Layout => {
                Some(signal(MENU_PATH, MENU_IFACE, "LayoutUpdated").append2(self.revision, 0i32))
            }
            Change::Props(ids) => {
                let mut m = signal(MENU_PATH, MENU_IFACE, "ItemsPropertiesUpdated");
                let mut ia = IterAppend::new(&mut m);
                self.append_group(&mut ia, ids, &[]);
                ia.append_array(&Signature::from("(ias)"), |_| {});
                Some(m)
            }
        }
    }
}

/// Only gives the introspection data the right type; the reply is written by hand.
pub struct LayoutSig;
impl Arg for LayoutSig {
    const ARG_TYPE: ArgType = ArgType::Struct;
    fn signature() -> Signature<'static> {
        Signature::from("(ia{sv}av)")
    }
}
impl Append for LayoutSig {
    fn append_by_ref(&self, _: &mut IterAppend) {
        unreachable!("written by hand")
    }
}

type Event = (i32, String, Variant<Box<dyn RefArg>>, u32);

fn unknown(id: i32) -> MethodErr {
    MethodErr::from((
        "org.freedesktop.DBus.Error.InvalidArgs",
        format!("unknown menu id {id}"),
    ))
}

pub fn register_iface(cr: &mut Crossroads) -> IfaceToken<Menu> {
    cr.register(MENU_IFACE, |b: &mut IfaceBuilder<Menu>| {
        b.property("Version")
            .get(|_, _| Ok(3u32))
            .emits_changed_const();
        b.property("TextDirection")
            .get(|_, _| Ok("ltr".to_string()))
            .emits_changed_const();
        b.property("Status")
            .get(|_, _| Ok("normal".to_string()))
            .emits_changed_false();
        b.property("IconThemePath")
            .get(|_, _| Ok(Vec::<String>::new()))
            .emits_changed_false();

        b.method_with_cr_custom::<(i32, i32, Vec<String>), (u32, LayoutSig), _, _>(
            "GetLayout",
            ("parentId", "recursionDepth", "propertyNames"),
            ("revision", "layout"),
            |mut ctx, cr, (parent, depth, names)| {
                let path = ctx.path().clone();
                match cr.data_mut::<Menu>(&path) {
                    Some(m) => match m.index(parent) {
                        Some(ix) => ctx.do_reply(|msg| {
                            let mut ia = IterAppend::new(msg);
                            ia.append(m.revision);
                            m.append_layout(&mut ia, ix, depth, &names);
                        }),
                        None => {
                            ctx.reply::<()>(Err(unknown(parent)));
                        }
                    },
                    None => {
                        ctx.reply::<()>(Err(MethodErr::no_path(&path)));
                    }
                }
                Some(ctx)
            },
        );
        b.method_with_cr_custom::<(Vec<i32>, Vec<String>), (Vec<(i32, PropMap)>,), _, _>(
            "GetGroupProperties",
            ("ids", "propertyNames"),
            ("properties",),
            |mut ctx, cr, (ids, names)| {
                let path = ctx.path().clone();
                if let Some(m) = cr.data_mut::<Menu>(&path) {
                    ctx.do_reply(|msg| m.append_group(&mut IterAppend::new(msg), &ids, &names));
                }
                Some(ctx)
            },
        );
        b.method_with_cr_custom::<(i32, String), (Variant<String>,), _, _>(
            "GetProperty",
            ("id", "name"),
            ("value",),
            |mut ctx, cr, (id, name)| {
                let path = ctx.path().clone();
                let Some(m) = cr.data_mut::<Menu>(&path) else {
                    return Some(ctx);
                };
                match m
                    .index(id)
                    .and_then(|ix| m.props(ix).find(|(k, _)| *k == name))
                {
                    Some((_, v)) => ctx.do_reply(|msg| v.append_variant(&mut IterAppend::new(msg))),
                    None => {
                        ctx.reply::<()>(Err(MethodErr::from((
                            "org.freedesktop.DBus.Error.InvalidArgs",
                            format!("no property {name} on {id}"),
                        ))));
                    }
                }
                Some(ctx)
            },
        );
        b.method(
            "Event",
            ("id", "eventId", "data", "timestamp"),
            (),
            |_, m: &mut Menu, (id, ev, _data, _ts): Event| {
                if ev == "clicked"
                    && let Some(key) = m.key_of(id)
                {
                    let key = key.to_string();
                    m.clicked.push(key);
                }
                Ok(())
            },
        );
        b.method(
            "EventGroup",
            ("events",),
            ("idErrors",),
            |_, m: &mut Menu, (events,): (Vec<Event>,)| {
                let mut errors = Vec::new();
                for (id, ev, _, _) in events {
                    match m.key_of(id).map(str::to_string) {
                        Some(key) if ev == "clicked" => m.clicked.push(key),
                        Some(_) => {}
                        None => errors.push(id),
                    }
                }
                Ok((errors,))
            },
        );
        b.method(
            "AboutToShow",
            ("id",),
            ("needUpdate",),
            |_, _: &mut Menu, (_id,): (i32,)| Ok((false,)),
        );
        b.method(
            "AboutToShowGroup",
            ("ids",),
            ("updatesNeeded", "idErrors"),
            |_, m: &mut Menu, (ids,): (Vec<i32>,)| {
                let errors: Vec<i32> = ids
                    .into_iter()
                    .filter(|id| m.index(*id).is_none())
                    .collect();
                Ok((Vec::<i32>::new(), errors))
            },
        );
        b.signal::<(u32, i32), _>("LayoutUpdated", ("revision", "parent"));
        b.signal::<(Vec<(i32, PropMap)>, Vec<(i32, Vec<String>)>), _>(
            "ItemsPropertiesUpdated",
            ("updatedProps", "removedProps"),
        );
        b.signal::<(i32, u32), _>("ItemActivationRequested", ("id", "timestamp"));
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tray(json: &str) -> Vec<TrayItem> {
        serde_json::from_str(json).unwrap()
    }

    const T1: &str = r#"[{"id":"outputs","label":"Play on","items":[{"id":"output:pw:a","label":"Head_phones","checked":true},{"id":"output:pw:b","label":"Speakers","checked":false}]},{"id":"bypass","label":"EQ on","checked":true},{"id":"x","label":"-"},{"id":"running","label":"Audio processing","checked":true}]"#;

    #[test]
    fn diff_kinds() {
        let mut m = Menu::new("FreeSeries");
        assert_eq!(m.revision, 1);
        assert_eq!(m.set("FreeSeries", &tray(T1)), Change::Layout);
        assert_eq!(m.revision, 2);
        assert_eq!(m.set("FreeSeries", &tray(T1)), Change::None);
        let flipped = T1.replace(
            r#""label":"EQ on","checked":true"#,
            r#""label":"EQ on","checked":false"#,
        );
        let id = m.id_of("bypass").unwrap();
        assert_eq!(
            m.set("FreeSeries", &tray(&flipped)),
            Change::Props(vec![id])
        );
        assert_eq!(m.revision, 2, "property-only change keeps the revision");
        // ids are stable across a structural change
        let fewer = r#"[{"id":"bypass","label":"EQ on","checked":true}]"#;
        assert_eq!(m.set("FreeSeries", &tray(fewer)), Change::Layout);
        assert_eq!(m.id_of("bypass"), Some(id));
        assert_eq!(m.id_of(OPEN), Some(1));
    }

    #[test]
    fn mnemonic_escape() {
        let mut m = Menu::new("FreeSeries");
        m.set("FreeSeries", &tray(T1));
        let ix = m.index(m.id_of("output:pw:a").unwrap()).unwrap();
        assert_eq!(m.nodes[ix].label, "Head__phones");
    }
}
