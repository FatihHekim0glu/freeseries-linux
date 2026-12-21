//! owned by the native window's Devices page (S4): the headphone-correction (AutoEq) lookups, so the window
//! needs no network code and keeps no index in memory.
//!
//! - `ui_autoeq_search {query}` -> `{state: "ready" | "loading" | "failed", error?, results: [{name, source, path}]}`.
//!   Fewer than 2 non-space characters match nothing. While the index is being downloaded the state is
//!   `loading` and the window asks again shortly. At most 40 hits, in index order, every word matching.
//! - `devices_state {correctionFor?: id}` -> the whole Devices/Setup view, derived here so the window keeps no rules:
//!   `{main: {name, fullName, defaultIsMain: bool|null} | null, defaultState: "default"|"takes"|"not"|"", extras: [name],
//!   outputs: [{id, name, state: "playing"|"online"|"offline", pinned, unused}], available: [{id, name}] (by name),
//!   all: [{id, name, isOutput}], autoSwitch, chosen, running, canStart, engine, error, doubledSpatial: [name],
//!   correctionTarget: {id, name, correction: {name}|null, earTest: {date}|null, playing} | null, spatial}`.
//!   The `devices` event is the nudge to ask again (it is also sent when the system default output changes).
//! - `output_add {id}`, `output_remove {id}` (clears `chosen` when it was this id), `output_move {id, to}`,
//!   `correction_clear {outputId}` -> null; each stores the setting and sends `settings-changed` to the window.
//! - `autoeq_use {outputId, path}` (name from the index entry) -> deferred null: downloads, parses and stores the
//!   correction on that output and applies it live if that output plays.
//! - `ui_autoeq_fetch {name, path?}` -> `{name, preset}`: downloads and parses that model's ParametricEQ text (later,
//!   from the main loop). `path` (from the search hit) picks the exact entry: the index lists one model from several
//!   sources. Without it the first entry of that name is used. The window stores the preset as the output's
//!   correction through `settings_patch`. (DESIGN 6.7 names this `autoeq_use {outputId, path}`; the window keeps the
//!   write to `outputs` because `patch()` is the README seam, the entry choice is what matters.)

use std::io::BufRead;

use serde_json::{Value, json};

use serde_json::value::RawValue;

use super::{Call, Handled};
use crate::daemon::cx;
use crate::ipc;
use crate::policy::ordmap::OrdMap;
use crate::policy::settings::{self, Json, SavedOutput};
use crate::policy::{autoeq, jsnum};

pub const LIMIT: usize = 40;

pub fn handle(call: &Call) -> Handled {
    match call.cmd {
        "ui_autoeq_search" => search(call),
        "ui_autoeq_fetch" => fetch(call),
        "devices_state" => devices_state(call).into(),
        "output_add" => output_add(call).into(),
        "output_remove" => output_remove(call).into(),
        "output_move" => output_move(call).into(),
        "correction_clear" => correction_clear(call).into(),
        "autoeq_use" => autoeq_use(call),
        _ => Handled::NotMine,
    }
}

/// The hits of `query` in an index stream: `{name, source, path}` each.
pub fn hits(r: impl BufRead, query: &str, limit: usize) -> std::io::Result<Vec<Value>> {
    let words = autoeq::query_words(query);
    let mut out = Vec::new();
    if limit == 0 || query.trim().chars().count() < 2 {
        return Ok(out);
    }
    let mut lower = String::new();
    autoeq::for_each_entry(r, |e| {
        lower.clear();
        lower.push_str(&e.name.to_lowercase());
        if words.iter().all(|w| lower.contains(w.as_str())) {
            out.push(json!({"name": e.name, "source": e.source, "path": e.path}));
        }
        out.len() < limit
    })?;
    Ok(out)
}

fn search(call: &Call) -> Handled {
    let query: String = match call.get("query") {
        Ok(q) => q,
        Err(e) => return Handled::Now(Err(e)),
    };
    if query.trim().chars().count() < 2 {
        return Handled::Now(Ok(json!({"state": "ready", "results": []})));
    }
    let cx = cx();
    // While the index downloads the reply waits for it (no retry loop in the window).
    if autoeq::index(&cx) == autoeq::Index::Downloading {
        let reply = call.later();
        autoeq::on_index_done(move || {
            let cx = crate::daemon::cx();
            reply.send(match autoeq::index(&cx) {
                autoeq::Index::Downloading => Ok(json!({"state": "failed", "error": "the download did not finish", "results": []})),
                _ => search_now(&query),
            })
        });
        return Handled::Later;
    }
    Handled::Now(search_now(&query))
}

fn search_now(query: &str) -> Result<Value, String> {
    let cx = cx();
    match autoeq::index(&cx) {
        autoeq::Index::Downloading => Ok(json!({"state": "loading", "results": []})),
        autoeq::Index::Failed(e) => Ok(json!({"state": "failed", "error": e, "results": []})),
        autoeq::Index::Ready => {
            let f = std::fs::File::open(cx.paths.autoeq_index()).map_err(|e| e.to_string())?;
            let r = std::io::BufReader::with_capacity(4096, f);
            let results = hits(r, query, LIMIT).map_err(|e| e.to_string())?;
            Ok(json!({"state": "ready", "results": results}))
        }
    }
}

/// The entry with exactly this name and path in an index stream.
pub fn find_path(
    r: impl BufRead,
    name: &str,
    path: &str,
) -> std::io::Result<Option<autoeq::Entry>> {
    let mut hit = None;
    autoeq::for_each_entry(r, |e| {
        if e.name == name && e.path == path {
            hit = Some(e.to_owned());
            false
        } else {
            true
        }
    })?;
    Ok(hit)
}

fn fetch(call: &Call) -> Handled {
    let name: String = match call.get("name") {
        Ok(n) => n,
        Err(e) => return Handled::Now(Err(e)),
    };
    let path: Option<String> = call.get("path").ok().filter(|p: &String| !p.is_empty());
    let cx = cx();
    let found = match &path {
        Some(p) => {
            autoeq::open_index(&cx).and_then(|r| find_path(r, &name, p).map_err(|e| e.to_string()))
        }
        None => autoeq::find_cached(&cx, &name),
    };
    let entry = match found {
        Ok(Some(e)) => e,
        Ok(None) => return Handled::Now(Err(format!("no measurement named {name}"))),
        Err(e) => return Handled::Now(Err(e)),
    };
    let reply = call.later();
    autoeq::fetch_preset(&cx, &entry, move |r| {
        reply.send(r.and_then(|preset| {
            serde_json::to_value(&preset)
                .map(|p| json!({"name": name, "preset": p}))
                .map_err(|e| e.to_string())
        }))
    });
    Handled::Later
}

// ---------------------------------------------------------------------------------------------- devices_state

fn ask(cmd: &str, args: Value) -> Option<Value> {
    let id = json!(0);
    match super::dispatch(&Call::new(cmd, &args, 0, &id)) {
        Handled::Now(Ok(v)) => Some(v),
        _ => None,
    }
}

fn s_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn strip_parens(n: &str) -> String {
    match (n.find(" ("), n.ends_with(')')) {
        (Some(i), true) => n[..i].to_string(),
        _ => n.to_string(),
    }
}

fn role_in(d: &Value, roles: &[&str]) -> bool {
    d.get("role")
        .and_then(Value::as_str)
        .is_some_and(|r| roles.contains(&r))
}

/// The view from its inputs: `list_outputs`, the engine status, `headset_state`, the system default sink id,
/// `spatial_state`, and the stored settings (`outputs`, `chosen`, `autoSwitch`, `running`, `source`).
pub fn build_state(
    devices: &Value,
    status: &Value,
    headset: &Value,
    default_id: Option<&str>,
    spatial: &Value,
    saved: &Value,
    correction_for: Option<&str>,
) -> Value {
    let devs: Vec<&Value> = devices
        .as_array()
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let outs: Vec<&Value> = saved
        .get("outputs")
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let ids: Vec<&str> = outs.iter().map(|o| s_of(o, "id")).collect();
    let auto = saved
        .get("autoSwitch")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let chosen = saved
        .get("chosen")
        .and_then(Value::as_str)
        .filter(|c| !c.is_empty());
    let pinned = chosen.filter(|c| ids.contains(c));
    let first = pinned.or_else(|| ids.first().copied());
    let st = s_of(status, "state");
    let active = (st == "running")
        .then(|| s_of(status, "output"))
        .filter(|s| !s.is_empty());
    let away = (headset.get("online").and_then(Value::as_bool) == Some(false))
        .then(|| headset.get("model").and_then(Value::as_str))
        .flatten()
        .map(|m| m.strip_suffix(" Wireless").unwrap_or(m).to_string());
    let detected = devs.iter().find(|d| role_in(d, &["main"])).copied();
    let virt = detected
        .map(|d| s_of(d, "id"))
        .or_else(|| saved.get("source").and_then(Value::as_str));
    let dev_name = |id: &str, saved_name: &str| {
        devs.iter()
            .find(|d| s_of(d, "id") == id)
            .map(|d| s_of(d, "name"))
            .unwrap_or(saved_name)
            .to_string()
    };

    let default_state = match detected {
        Some(d) if default_id == Some(s_of(d, "id")) => "default",
        Some(_) if st != "running" && st != "reconnecting" => "takes",
        Some(_) => "not",
        None => "",
    };
    let extras: Vec<String> = devs
        .iter()
        .filter(|d| {
            role_in(d, &["main", "media", "chat"])
                && Some(s_of(d, "id")) != virt
                && s_of(d, "name").to_lowercase().starts_with("freeseries ")
        })
        .map(|d| strip_parens(s_of(d, "name")))
        .collect();
    let outputs: Vec<Value> = outs
        .iter()
        .map(|o| {
            let id = s_of(o, "id");
            let name = dev_name(id, s_of(o, "name"));
            let online = devs.iter().any(|d| s_of(d, "id") == id) && !away.as_ref().is_some_and(|a| name.contains(a.as_str()));
            let state = if Some(id) == active { "playing" } else if online { "online" } else { "offline" };
            json!({"id": id, "name": name, "state": state, "pinned": chosen == Some(id), "unused": !auto && Some(id) != first})
        })
        .collect();
    let mut available: Vec<(String, Value)> = devs
        .iter()
        .filter(|d| {
            Some(s_of(d, "id")) != virt
                && !ids.contains(&s_of(d, "id"))
                && !role_in(d, &["main", "media", "chat", "mic", "micFeed"])
        })
        .map(|d| {
            (
                s_of(d, "name").to_lowercase(),
                json!({"id": s_of(d, "id"), "name": s_of(d, "name")}),
            )
        })
        .collect();
    available.sort_by(|a, b| a.0.cmp(&b.0));
    let all: Vec<Value> = devs.iter().map(|d| json!({"id": s_of(d, "id"), "name": s_of(d, "name"), "isOutput": ids.contains(&s_of(d, "id"))})).collect();
    let virt_spatial = virt
        .and_then(|v| devs.iter().find(|d| s_of(d, "id") == v))
        .is_some_and(|d| d.get("spatial").and_then(Value::as_bool) == Some(true));
    let doubled: Vec<String> = if virt_spatial {
        devs.iter()
            .filter(|d| {
                ids.contains(&s_of(d, "id"))
                    && d.get("spatial").and_then(Value::as_bool) == Some(true)
            })
            .map(|d| strip_parens(s_of(d, "name")))
            .collect()
    } else {
        vec![]
    };
    let want = correction_for
        .map(str::to_string)
        .or_else(|| active.map(str::to_string))
        .or_else(|| first.map(str::to_string));
    let target = want.and_then(|w| outs.iter().find(|o| s_of(o, "id") == w).copied()).map(|o| {
        let id = s_of(o, "id");
        let corr = o.get("correction").filter(|c| !c.is_null()).map(|c| json!({"name": s_of(c, "name")}));
        let ear = o.get("earTest").filter(|e| !e.is_null()).map(|e| json!({"date": s_of(e, "date")}));
        json!({"id": id, "name": dev_name(id, s_of(o, "name")), "correction": corr, "earTest": ear, "playing": Some(id) == active})
    });
    let error = if st == "reconnecting" {
        s_of(status, "error")
    } else {
        ""
    };
    json!({
        "main": detected.map(|d| json!({"name": strip_parens(s_of(d, "name")), "fullName": s_of(d, "name"), "defaultIsMain": default_id.map(|x| x == s_of(d, "id"))})),
        "defaultState": default_state,
        "extras": extras,
        "outputs": outputs,
        "available": available.into_iter().map(|a| a.1).collect::<Vec<_>>(),
        "all": all,
        "autoSwitch": auto,
        "chosen": chosen,
        "running": saved.get("running").and_then(Value::as_bool).unwrap_or(false),
        "canStart": virt.is_some() && !outs.is_empty(),
        "engine": st,
        "error": error,
        "doubledSpatial": doubled,
        "correctionTarget": target,
        "spatial": spatial,
    })
}

fn devices_state(call: &Call) -> Result<Value, String> {
    let for_id: Option<String> = call.get("correction_for")?;
    let saved = settings::with(|s| serde_json::to_value(s))
        .ok_or("settings are not loaded yet")?
        .map_err(|e| e.to_string())?;
    let devices = ask("list_outputs", Value::Null).unwrap_or_else(|| json!([]));
    let status = ask("snapshot", Value::Null)
        .and_then(|v| v.get("status").cloned())
        .unwrap_or_else(|| json!({"state": "stopped"}));
    let headset = ask("headset_state", Value::Null).unwrap_or(Value::Null);
    let default = ask("default_output", Value::Null).and_then(|v| v.as_str().map(str::to_string));
    let spatial = ask("spatial_state", Value::Null).unwrap_or(Value::Null);
    Ok(build_state(
        &devices,
        &status,
        &headset,
        default.as_deref(),
        &spatial,
        &saved,
        for_id.as_deref(),
    ))
}

// ---------------------------------------------------------------------------------------------- edits

/// Stores `outputs` (and `chosen` when given; `Some(None)` clears it), then tells the window.
fn store(outs: &[SavedOutput], chosen: Option<Option<String>>) -> Result<(), String> {
    let mut patch = OrdMap::new();
    let text = serde_json::to_string(outs).map_err(|e| e.to_string())?;
    patch.insert(
        "outputs".to_string(),
        Json::parse(&text).ok_or("outputs: not JSON")?,
    );
    let mut keys = vec!["outputs"];
    if let Some(c) = chosen {
        patch.insert("chosen".to_string(), c.map_or(Json::Null, Json::Str));
        keys.push("chosen");
    }
    settings::patch_from_ui(&Json::Obj(patch))?;
    notify(&keys);
    Ok(())
}

/// `settings-changed` with the daemon's values of `keys`, to the window that asked too (the plain
/// `settings_patch` skips its sender; these commands carry no values back).
fn notify(keys: &[&str]) {
    let Some(ui) = ipc::ui_client() else { return };
    let Some(Json::Obj(mut now)) = settings::with(|s| s.to_json()).and_then(|t| Json::parse(&t))
    else {
        return;
    };
    let mut out = OrdMap::new();
    for k in keys {
        if let Some(v) = now.remove(k) {
            out.insert((*k).to_string(), v);
        }
    }
    if let Ok(raw) = RawValue::from_string(jsnum::to_js_string(&Json::Obj(out))) {
        ipc::send_event_raw(ui, "settings-changed", &raw);
    }
}

fn saved_outputs() -> Result<(Vec<SavedOutput>, Option<String>), String> {
    settings::with(|s| (s.outputs.clone(), s.chosen.clone()))
        .ok_or_else(|| "settings are not loaded yet".to_string())
}

fn output_add(call: &Call) -> Result<Value, String> {
    let id: String = call.get("id")?;
    let (mut outs, _) = saved_outputs()?;
    if outs.iter().any(|o| o.id == id) {
        return Ok(Value::Null);
    }
    let name = ask("list_outputs", Value::Null)
        .and_then(|d| {
            d.as_array().and_then(|a| {
                a.iter()
                    .find(|x| s_of(x, "id") == id)
                    .map(|x| s_of(x, "name").to_string())
            })
        })
        .unwrap_or_default();
    let o: SavedOutput =
        serde_json::from_value(json!({"id": id, "name": name})).map_err(|e| e.to_string())?;
    outs.push(o);
    store(&outs, None)?;
    Ok(Value::Null)
}

fn output_remove(call: &Call) -> Result<Value, String> {
    let id: String = call.get("id")?;
    let (mut outs, chosen) = saved_outputs()?;
    let n = outs.len();
    outs.retain(|o| o.id != id);
    if outs.len() == n {
        return Ok(Value::Null);
    }
    store(
        &outs,
        (chosen.as_deref() == Some(id.as_str())).then_some(None),
    )?;
    Ok(Value::Null)
}

fn output_move(call: &Call) -> Result<Value, String> {
    let id: String = call.get("id")?;
    let to: usize = call.get("to")?;
    let (mut outs, _) = saved_outputs()?;
    let from = outs
        .iter()
        .position(|o| o.id == id)
        .ok_or("no such output")?;
    if to >= outs.len() {
        return Err("output_move: `to` is past the end".into());
    }
    if from != to {
        let o = outs.remove(from);
        outs.insert(to, o);
        store(&outs, None)?;
    }
    Ok(Value::Null)
}

fn set_correction(output_id: &str, corr: Option<settings::NamedPreset>) -> Result<(), String> {
    let (mut outs, _) = saved_outputs()?;
    let o = outs
        .iter_mut()
        .find(|o| o.id == output_id)
        .ok_or("no such output")?;
    o.correction = corr.clone().map(Some);
    store(&outs, None)?;
    // Playing on it: the engine follows at once (App.tsx applyCorrection).
    let status = ask("snapshot", Value::Null)
        .and_then(|v| v.get("status").cloned())
        .unwrap_or(Value::Null);
    if s_of(&status, "state") == "running" && s_of(&status, "output") == output_id {
        let preset = corr.map_or_else(
            || json!({"preampDb": 0, "bands": []}),
            |c| serde_json::to_value(c.preset).unwrap_or(Value::Null),
        );
        ask("set_preset", json!({"preset": preset}));
    }
    Ok(())
}

fn correction_clear(call: &Call) -> Result<Value, String> {
    let id: String = call.get("output_id")?;
    set_correction(&id, None)?;
    Ok(Value::Null)
}

fn autoeq_use(call: &Call) -> Handled {
    let (id, path, name): (String, String, Option<String>) =
        match (call.get("output_id"), call.get("path"), call.get("name")) {
            (Ok(a), Ok(b), Ok(c)) => (a, b, c),
            (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => return Handled::Now(Err(e)),
        };
    let cx = cx();
    let entry = match autoeq::open_index(&cx)
        .and_then(|r| find_by_path(r, &path).map_err(|e| e.to_string()))
    {
        Ok(Some(e)) => e,
        Ok(None) => return Handled::Now(Err(format!("no measurement at {path}"))),
        Err(e) => return Handled::Now(Err(e)),
    };
    let name = name.unwrap_or_else(|| entry.name.clone());
    let reply = call.later();
    autoeq::fetch_preset(&cx, &entry, move |r| {
        reply.send(r.and_then(|preset| {
            set_correction(&id, Some(settings::NamedPreset { name, preset }))?;
            Ok(Value::Null)
        }))
    });
    Handled::Later
}

/// The entry with exactly this path in an index stream.
pub fn find_by_path(r: impl BufRead, path: &str) -> std::io::Result<Option<autoeq::Entry>> {
    let mut hit = None;
    autoeq::for_each_entry(r, |e| {
        if e.path == path {
            hit = Some(e.to_owned());
            false
        } else {
            true
        }
    })?;
    Ok(hit)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INDEX: &str = "# Index\n\
- [Sennheiser HD 600](./oratory1990/over-ear/Sennheiser%20HD%20600) by oratory1990 on GRAS 43AG-7\n\
- [Apple AirPods Pro](./Rtings/in-ear/Apple%20AirPods%20Pro) by Rtings\n\
- [Apple AirPods Max](./oratory1990/over-ear/Apple%20AirPods%20Max) by oratory1990\n";

    #[test]
    fn words_are_anded_and_short_queries_match_nothing() {
        let h = hits(INDEX.as_bytes(), "airpods pro", 40).unwrap();
        assert_eq!(h.len(), 1);
        assert_eq!(h[0]["name"], "Apple AirPods Pro");
        assert_eq!(h[0]["source"], "Rtings");
        assert_eq!(hits(INDEX.as_bytes(), "a", 40).unwrap().len(), 0);
        assert_eq!(hits(INDEX.as_bytes(), "apple", 1).unwrap().len(), 1);
        assert_eq!(
            hits(INDEX.as_bytes(), "hd 600", 40).unwrap()[0]["source"],
            "oratory1990 on GRAS 43AG-7"
        );
    }

    #[test]
    fn duplicate_names_are_told_apart_by_path() {
        let idx = "- [Sennheiser HD 650](./oratory1990/over-ear/Sennheiser%20HD%20650) by oratory1990\n\
- [Sennheiser HD 650](./crinacle/over-ear/Sennheiser%20HD%20650) by crinacle\n";
        let h = hits(idx.as_bytes(), "hd 650", 40).unwrap();
        assert_eq!(h.len(), 2);
        let p2 = h[1]["path"].as_str().unwrap();
        let e = find_path(idx.as_bytes(), "Sennheiser HD 650", p2)
            .unwrap()
            .unwrap();
        assert_eq!(e.source, "crinacle");
        assert!(
            find_path(idx.as_bytes(), "Sennheiser HD 650", "nope")
                .unwrap()
                .is_none()
        );
    }

    fn fixture() -> (Value, Value, Value) {
        let devices = json!([
            {"id": "pw:freeseries.main", "name": "FreeSeries (Main)", "role": "main"},
            {"id": "pw:freeseries.media", "name": "FreeSeries Media", "role": "media"},
            {"id": "pw:b", "name": "Speakers"},
            {"id": "pw:a", "name": "Arctis (8- Nova Pro Wireless)", "spatial": true},
            {"id": "pw:z", "name": "zeta"},
        ]);
        let saved = json!({
            "outputs": [{"id": "pw:a", "name": "Arctis"}, {"id": "pw:gone", "name": "Old"}],
            "chosen": "pw:gone", "autoSwitch": true, "running": true
        });
        (
            devices,
            json!({"state": "running", "output": "pw:a"}),
            saved,
        )
    }

    #[test]
    fn the_view_is_derived_in_the_daemon() {
        // parity: DV-02
        let (devices, status, saved) = fixture();
        let headset = json!({"online": false, "model": "Nova Pro Wireless"});
        let v = build_state(
            &devices,
            &status,
            &headset,
            Some("pw:freeseries.main"),
            &Value::Null,
            &saved,
            None,
        );
        assert_eq!(
            v["main"],
            json!({"name": "FreeSeries", "fullName": "FreeSeries (Main)", "defaultIsMain": true})
        );
        assert_eq!(v["defaultState"], "default");
        assert_eq!(v["extras"], json!(["FreeSeries Media"]));
        assert_eq!(v["outputs"][0]["state"], "playing");
        assert_eq!(v["outputs"][1]["state"], "offline");
        assert_eq!(v["outputs"][1]["pinned"], true);
        let names: Vec<&str> = v["available"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            ["Speakers", "zeta"],
            "sorted by name, outputs and own devices left out"
        );
        assert_eq!(v["correctionTarget"]["id"], "pw:a", "the playing output");
        assert_eq!(v["canStart"], true);
        let v = build_state(
            &devices,
            &status,
            &headset,
            None,
            &Value::Null,
            &saved,
            Some("pw:gone"),
        );
        assert_eq!(v["main"]["defaultIsMain"], Value::Null);
        assert_eq!(v["correctionTarget"]["id"], "pw:gone");
        assert_eq!(
            v["doubledSpatial"],
            json!([]),
            "the main device is not spatial"
        );
        // headset away: the playing wireless output is offline only when it is not the active one
        let stopped = json!({"state": "stopped"});
        let v = build_state(
            &devices,
            &stopped,
            &headset,
            Some("pw:b"),
            &Value::Null,
            &saved,
            None,
        );
        assert_eq!(v["outputs"][0]["state"], "offline");
        assert_eq!(v["defaultState"], "takes");
    }

    #[test]
    fn an_index_entry_is_found_by_path_alone() {
        let idx = "- [Sennheiser HD 650](./a/Sennheiser%20HD%20650) by a\n- [Sennheiser HD 650](./b/Sennheiser%20HD%20650) by b\n";
        let h = hits(idx.as_bytes(), "hd 650", 40).unwrap();
        let e = find_by_path(idx.as_bytes(), h[1]["path"].as_str().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(e.source, "b");
    }
}
