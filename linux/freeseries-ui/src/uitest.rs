//! Interaction test rig (feature `uitest`, never in the dist build; tools/linux/slint-uitest.sh, tests/common).
//!
//! The headless compositor cannot inject input, so the window drives itself: when FREESERIES_UITEST_SOCK names a
//! unix socket path, a thread listens there and executes one command per line on the UI thread, with Slint's own
//! window events (`Window::dispatch_event`) and element queries (accessible labels, element ids), i.e. the same
//! path a real pointer or key takes through the item tree. Nothing runs without the variable; no timer.
//!
//! Protocol: a request is one line of words (shell-like quoting: "double quotes", backslash); the answer is one
//! line, `ok <json>` or `err <message>`.
//!   sel = `Label` (exact accessible label) | `has:Part` (label contains) | `id:Comp::name` (element id; needs the
//!         debug info this feature compiles in); a `role:` prefix keeps one role (`switch:Start on login`, `text:Mixer`,
//!         `button:...`, `textinput:` for the n-th text field; several elements share a label: a Row's text, its switch); a trailing `#n` picks the n-th match.
//!   prop <sel> <property> (a testable property of the element, as text: `has-focus` of a FocusScope id) | hover <sel> (pointer moves onto it, no press) | click <sel> | clickxy <x> <y> | dblclickxy <x> <y> | drag <sel> <dx> <dy> | dragxy <x1> <y1> <x2> <y2> | wheel <sel> <dx> <dy> |
//!   wheelxy <x> <y> <dx> <dy> | type <text> | key <Name|Ctrl+Name|char> | set <sel> <text> (accessible value of a text
//!   field) | get <sel> | list | tree | page | size | shot <png> | close | ping
//!   `list`/`tree`: every element with an accessible role: {role,label,value,checked,enabled,x,y,w,h}.
use crate::{AppWindow, Shell};
use i_slint_backend_testing::{ElementHandle, ElementQuery};
use serde_json::{Value, json};
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, SharedString};
use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::sync::mpsc;

thread_local! { static APP: RefCell<Option<slint::Weak<AppWindow>>> = const { RefCell::new(None) }; }

/// Call on the UI thread once the window exists. Does nothing unless FREESERIES_UITEST_SOCK is set.
pub fn start(app: &AppWindow) {
    let Ok(path) = std::env::var("FREESERIES_UITEST_SOCK") else { return };
    APP.with(|a| *a.borrow_mut() = Some(app.as_weak()));
    let _ = std::fs::remove_file(&path);
    let l = UnixListener::bind(&path).expect("uitest socket");
    std::thread::Builder::new()
        .name("uitest".into())
        .spawn(move || {
            for conn in l.incoming().flatten() {
                let mut w = conn.try_clone().unwrap();
                for line in BufReader::new(conn).lines().map_while(Result::ok) {
                    let (tx, rx) = mpsc::channel::<String>();
                    let words = words(&line);
                    let queued = slint::invoke_from_event_loop(move || {
                        let r = APP.with(|a| a.borrow().as_ref().and_then(|w| w.upgrade())).map(|app| run(&app, &words));
                        let _ = tx.send(match r {
                            Some(Ok(v)) => format!("ok {v}"),
                            Some(Err(e)) => format!("err {e}"),
                            None => "err window gone".into(),
                        });
                    });
                    let reply = if queued.is_err() { "err event loop gone".into() } else { rx.recv().unwrap_or_else(|_| "err no answer".into()) };
                    if writeln!(w, "{}", reply.replace('\n', " ")).is_err() {
                        break;
                    }
                }
            }
        })
        .expect("uitest thread");
}

fn words(line: &str) -> Vec<String> {
    let (mut out, mut cur, mut q, mut has, mut esc) = (Vec::new(), String::new(), false, false, false);
    for c in line.trim_end_matches(['\r', '\n']).chars() {
        match c {
            _ if esc => (cur.push(c), esc = false).0,
            '\\' => esc = true,
            '"' => (q = !q, has = true).0,
            c if c.is_whitespace() && !q => {
                if has || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => cur.push(c),
        }
    }
    if has || !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn find(app: &AppWindow, sel: &str) -> Result<ElementHandle, String> {
    let (sel, n) = match sel.rsplit_once('#') {
        Some((s, n)) if n.parse::<usize>().is_ok() && !s.is_empty() => (s, n.parse().unwrap()),
        _ => (sel, 0),
    };
    // `role:Label` (button, switch, text, slider, combobox, ...; case-insensitive) keeps only that role; `label:` forces a plain label.
    let (role, sel) = match sel.split_once(':') {
        Some((r, rest)) if !r.is_empty() && r.chars().all(|c| c.is_ascii_alphabetic()) && !["id", "has", "label"].contains(&r) => (Some(r.to_ascii_lowercase()), rest),
        Some(("label", rest)) => (None, rest),
        _ => (None, sel),
    };
    let (sel, part) = if let Some(p) = sel.strip_prefix("has:") { (p, true) } else { (sel, false) };
    let mut all: Vec<ElementHandle> = if let Some(id) = sel.strip_prefix("id:") {
        ElementHandle::find_by_element_id(app, id).collect()
    } else if sel.is_empty() && role.is_some() {
        ElementQuery::from_root(app).match_predicate(|_| true).find_all() // `textinput:`: any label (a text field has none)
    } else if part {
        let part = sel.to_string();
        ElementQuery::from_root(app).match_predicate(move |e| e.accessible_label().is_some_and(|l| l.contains(&part))).find_all()
    } else {
        ElementHandle::find_by_accessible_label(app, sel).collect()
    };
    if let Some(r) = &role {
        all.retain(|e| e.accessible_role().is_some_and(|x| format!("{x:?}").to_ascii_lowercase() == *r));
    }
    all.into_iter().nth(n).ok_or_else(|| format!("no element '{sel}' #{n} (try `list`)"))
}

fn center(e: &ElementHandle) -> (f32, f32) {
    let (p, s) = (e.absolute_position(), e.size());
    (p.x + s.width / 2.0, p.y + s.height / 2.0)
}

fn pos(x: f32, y: f32) -> LogicalPosition {
    LogicalPosition::new(x, y)
}

fn num(w: &[String], i: usize) -> Result<f32, String> {
    w.get(i).ok_or("missing number")?.parse().map_err(|_| format!("'{}' is not a number", w[i]))
}

fn describe(e: &ElementHandle) -> Value {
    let (p, s) = (e.absolute_position(), e.size());
    json!({
        "role": e.accessible_role().map(|r| format!("{r:?}")),
        "label": e.accessible_label().map(|s| s.to_string()),
        "value": e.accessible_value().map(|s| s.to_string()),
        "checked": e.accessible_checked(),
        "description": e.accessible_description().map(|s| s.to_string()),
        "expanded": e.accessible_expanded(),
        "enabled": e.accessible_enabled(),
        "id": e.id().map(|s| s.to_string()),
        "x": p.x, "y": p.y, "w": s.width, "h": s.height,
    })
}

fn click_at(app: &AppWindow, (x, y): (f32, f32)) {
    let w = app.window();
    let position = pos(x, y);
    w.dispatch_event(WindowEvent::PointerMoved { position });
    w.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    w.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
}

/// Press at `a`, move to `b` in steps of at most 4 px (below every drag threshold), release at `b`.
fn drag(app: &AppWindow, a: (f32, f32), b: (f32, f32)) {
    let w = app.window();
    w.dispatch_event(WindowEvent::PointerMoved { position: pos(a.0, a.1) });
    w.dispatch_event(WindowEvent::PointerPressed { position: pos(a.0, a.1), button: PointerEventButton::Left });
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let steps = (((dx * dx + dy * dy).sqrt() / 4.0).ceil() as usize).max(2);
    for i in 1..=steps {
        let t = i as f32 / steps as f32;
        w.dispatch_event(WindowEvent::PointerMoved { position: pos(a.0 + dx * t, a.1 + dy * t) });
    }
    w.dispatch_event(WindowEvent::PointerReleased { position: pos(b.0, b.1), button: PointerEventButton::Left });
}

fn key_text(name: &str) -> Option<SharedString> {
    let k = match name.to_ascii_lowercase().as_str() {
        "enter" | "return" => Key::Return,
        "escape" | "esc" => Key::Escape,
        "tab" => Key::Tab,
        "backspace" => Key::Backspace,
        "delete" => Key::Delete,
        "up" => Key::UpArrow,
        "down" => Key::DownArrow,
        "left" => Key::LeftArrow,
        "right" => Key::RightArrow,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" => Key::PageUp,
        "pagedown" => Key::PageDown,
        "space" => return Some(" ".into()),
        _ => return None,
    };
    Some(k.into())
}

fn press(app: &AppWindow, text: SharedString, mods: &[Key]) {
    let w = app.window();
    for m in mods {
        w.dispatch_event(WindowEvent::KeyPressed { text: (*m).into() });
    }
    w.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    w.dispatch_event(WindowEvent::KeyReleased { text });
    for m in mods.iter().rev() {
        w.dispatch_event(WindowEvent::KeyReleased { text: (*m).into() });
    }
}

fn run(app: &AppWindow, w: &[String]) -> Result<Value, String> {
    let cmd = w.first().ok_or("empty command")?.as_str();
    let arg = |i: usize| w.get(i).map(String::as_str).ok_or_else(|| format!("{cmd}: missing argument {i}"));
    match cmd {
        "ping" => Ok(json!("pong")),
        "click" => {
            let e = find(app, arg(1)?)?;
            click_at(app, center(&e));
            Ok(Value::Null)
        }
        "hover" => {
            let c = center(&find(app, arg(1)?)?);
            app.window().dispatch_event(WindowEvent::PointerMoved { position: pos(c.0, c.1) });
            Ok(Value::Null)
        }
        "prop" => {
            let e = find(app, arg(1)?)?;
            Ok(e.testable_property_value(arg(2)?).map(|v| json!(v.to_string())).unwrap_or(Value::Null))
        }
        "clickxy" => (click_at(app, (num(w, 1)?, num(w, 2)?)), Ok(Value::Null)).1,
        "dblclickxy" => {
            let at = (num(w, 1)?, num(w, 2)?);
            click_at(app, at);
            click_at(app, at);
            Ok(Value::Null)
        }
        "drag" => {
            let e = find(app, arg(1)?)?;
            let c = center(&e);
            drag(app, c, (c.0 + num(w, 2)?, c.1 + num(w, 3)?));
            Ok(Value::Null)
        }
        "dragxy" => (drag(app, (num(w, 1)?, num(w, 2)?), (num(w, 3)?, num(w, 4)?)), Ok(Value::Null)).1,
        "wheel" => {
            let c = center(&find(app, arg(1)?)?);
            let position = pos(c.0, c.1);
            app.window().dispatch_event(WindowEvent::PointerMoved { position });
            app.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: num(w, 2)?, delta_y: num(w, 3)? });
            Ok(Value::Null)
        }
        "wheelxy" => {
            let position = pos(num(w, 1)?, num(w, 2)?);
            app.window().dispatch_event(WindowEvent::PointerMoved { position });
            app.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: num(w, 3)?, delta_y: num(w, 4)? });
            Ok(Value::Null)
        }
        "type" => {
            for c in arg(1)?.chars() {
                press(app, c.to_string().into(), &[]);
            }
            Ok(Value::Null)
        }
        "key" => {
            let spec = arg(1)?;
            let (mods, name) = match spec.rsplit_once('+') {
                Some((m, n)) if !n.is_empty() => (m, n),
                _ => ("", spec),
            };
            let mods: Vec<Key> = mods
                .split('+')
                .filter(|m| !m.is_empty())
                .map(|m| match m.to_ascii_lowercase().as_str() {
                    "ctrl" | "control" => Ok(Key::Control),
                    "shift" => Ok(Key::Shift),
                    "alt" => Ok(Key::Alt),
                    "meta" | "super" => Ok(Key::Meta),
                    _ => Err(format!("unknown modifier '{m}'")),
                })
                .collect::<Result<_, _>>()?;
            let text = key_text(name).or_else(|| (name.chars().count() == 1).then(|| name.into())).ok_or_else(|| format!("unknown key '{name}'"))?;
            press(app, text, &mods);
            Ok(Value::Null)
        }
        "set" => {
            find(app, arg(1)?)?.set_accessible_value(arg(2)?.to_string());
            Ok(Value::Null)
        }
        "get" => Ok(describe(&find(app, arg(1)?)?)),
        "list" | "tree" => {
            let all = ElementQuery::from_root(app).match_predicate(|e| e.accessible_role().is_some_and(|r| format!("{r:?}") != "None")).find_all();
            Ok(Value::Array(all.iter().map(describe).collect()))
        }
        "all" => {
            let all = ElementQuery::from_root(app).match_predicate(|_| true).find_all();
            Ok(Value::Array(all.iter().map(|e| json!({"id": e.id().map(|s| s.to_string()), "type": e.type_name().map(|s| s.to_string()), "role": e.accessible_role().map(|r| format!("{r:?}")), "label": e.accessible_label().map(|s| s.to_string())})).collect()))
        }
        "page" => {
            let sh = app.global::<Shell>();
            Ok(json!({ "page": sh.get_page().to_string(), "channel": sh.get_channel().to_string(), "comparing": sh.get_comparing() }))
        }
        "size" => {
            let s = app.window().size();
            Ok(json!({ "w": s.width, "h": s.height, "scale": app.window().scale_factor() }))
        }
        "shot" => {
            let path = arg(1)?;
            let buf = app.window().take_snapshot().map_err(|e| e.to_string())?;
            crate::draw::write_png(path, buf.width(), buf.height(), buf.as_slice()).map_err(|e| e.to_string())?;
            Ok(json!({ "w": buf.width(), "h": buf.height() }))
        }
        "close" => {
            app.global::<Shell>().invoke_win_close();
            Ok(Value::Null)
        }
        _ => Err(format!("unknown command '{cmd}'")),
    }
}
