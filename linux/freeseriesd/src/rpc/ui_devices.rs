//! owned by the native window's Devices page (S4): the headphone-correction (AutoEq) lookups, so the window
//! needs no network code and keeps no index in memory.
//!
//! - `ui_autoeq_search {query}` -> `{state: "ready" | "loading" | "failed", error?, results: [{name, source, path}]}`.
//!   Fewer than 2 non-space characters match nothing. While the index is being downloaded the state is
//!   `loading` and the window asks again shortly. At most 40 hits, in index order, every word matching.
//! - `ui_autoeq_fetch {name, path?}` -> `{name, preset}`: downloads and parses that model's ParametricEQ text (later,
//!   from the main loop). `path` (from the search hit) picks the exact entry: the index lists one model from several
//!   sources. Without it the first entry of that name is used. The window stores the preset as the output's
//!   correction through `settings_patch`. (DESIGN 6.7 names this `autoeq_use {outputId, path}`; the window keeps the
//!   write to `outputs` because `patch()` is the README seam, the entry choice is what matters.)

use std::io::BufRead;

use serde_json::{Value, json};

use super::{Call, Handled};
use crate::daemon::cx;
use crate::policy::autoeq;

pub const LIMIT: usize = 40;

pub fn handle(call: &Call) -> Handled {
    match call.cmd {
        "ui_autoeq_search" => search(call).into(),
        "ui_autoeq_fetch" => fetch(call),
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

fn search(call: &Call) -> Result<Value, String> {
    let query: String = call.get("query")?;
    if query.trim().chars().count() < 2 {
        return Ok(json!({"state": "ready", "results": []}));
    }
    let cx = cx();
    match autoeq::index(&cx) {
        autoeq::Index::Downloading => Ok(json!({"state": "loading", "results": []})),
        autoeq::Index::Failed(e) => Ok(json!({"state": "failed", "error": e, "results": []})),
        autoeq::Index::Ready => {
            let f = std::fs::File::open(cx.paths.autoeq_index()).map_err(|e| e.to_string())?;
            let r = std::io::BufReader::with_capacity(4096, f);
            let results = hits(r, &query, LIMIT).map_err(|e| e.to_string())?;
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
}
