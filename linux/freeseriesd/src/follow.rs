//! owned by WP11: Follow the engine: the tray tooltip and notifications from `Failing`, hand-back of the default output when the engine stops or comes back.
//!
//! The Windows shell's `follow_engine` thread, event-driven (plan §8): `Engine::on_status` posts every
//! status change to the main loop, and the only timer is the one-shot "has it lasted a hiccup yet?"
//! (an iteration hook that asks for a wakeup only while a failure is young, so there is no 1 Hz thread).
//!
//! - Running on `o`: `Handback.running(o, main)`: take the default back unless the user moved it, and
//!   remember `o` as where it goes if we vanish.
//! - Stopped, or reconnecting for more than `HICCUP`: our pins are released and `Handback.away(ours)` moves
//!   the default to `o`. A shorter outage is a hiccup and changes nothing.
//! - A failure that lasted `HICCUP` shows in the tray tooltip and is told once as a notification.
//! - Quit: `Handback.away` (exit stage `Defaults`; the apps were released in stage `Apps`). SIGTERM, SIGINT
//!   and SIGHUP write no default (logout; plan §4): WirePlumber falls back by itself, and next start
//!   re-selects Main.
//! - Not before the `default` metadata is bound, WirePlumber has published `default.audio.sink` and `main` exists:
//!   `take_back` reads the effective default, and without it `moved_to` would be lost for good
//!   (pre-work verifier check V3).

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;

use freeseries::default_output::{DefaultOutput, Role};
use freeseries::engine::{DeviceRole, Status};

use crate::daemon::{Daemon, ExitReason, ExitStage, cx, try_cx};
use crate::pw::Event;
use crate::pw::defaults::PwDefaults;
use crate::pw::metadata::{Change, Which};
use crate::pw::registry::{ID_PREFIX, Kind, lock};
use crate::shared::failing::{Failing, HICCUP};
use crate::shared::handback::{Handback, Saved, Store as SavedStore};

/// What the tray's tooltip starts with (the Windows shell uses the package name).
const NAME: &str = "FreeSeries";

/// What to do about the default output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// The engine plays on this output: `Handback.running`.
    Running(String),
    /// The engine is gone: release our pins, `Handback.away`.
    Away,
}

/// What one look at the status decided.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Step {
    pub action: Option<Action>,
    /// Problems to tell the user now (once per failure).
    pub tell: Vec<String>,
    /// Problems that have lasted a hiccup: the tray tooltip's lines after the name.
    pub problems: Vec<String>,
}

/// The pure part: which output the engine is on, and how long the failures have lasted.
#[derive(Default)]
pub struct Tracker {
    playing_on: Option<String>,
    output: Failing,
    mic: Failing,
    mic_error: Option<String>,
    output_since: Option<Instant>,
    mic_since: Option<Instant>,
    output_shown: bool,
    mic_shown: bool,
    /// The engine plays but `Running` could not be acted on yet (WirePlumber has not said its default).
    deferred: bool,
}

impl Tracker {
    /// The mic's current error, if it is on and failing (WP12's word, shown as "Mic off: ..."); `tick` reads it.
    pub fn set_mic_error(&mut self, error: Option<String>) {
        self.mic_error = error;
    }

    /// The mic error the tracker was last told.
    pub fn mic_error(&self) -> Option<&str> {
        self.mic_error.as_deref()
    }

    /// The output the engine plays on, once acted on.
    pub fn playing_on(&self) -> Option<&str> {
        self.playing_on.as_deref()
    }

    /// Whether a `Running` is waiting for WirePlumber's default.
    pub fn deferred(&self) -> bool {
        self.deferred
    }

    /// The earliest moment a young failure turns into more than a hiccup, if one is young.
    pub fn deadline(&self) -> Option<Instant> {
        let out = self.output_since.filter(|_| !self.output_shown);
        let mic = self.mic_since.filter(|_| !self.mic_shown);
        [out, mic].into_iter().flatten().min().map(|t| t + HICCUP)
    }

    /// Takes the engine's status as of `now`. `ready`: the default metadata is bound and WirePlumber's
    /// effective default is known. Same decision table as the Windows `follow_engine`.
    pub fn step(&mut self, status: &Status, ready: bool, now: Instant) -> Step {
        let reconnecting = matches!(status, Status::Reconnecting { .. });
        self.output_since = if reconnecting {
            Some(self.output_since.unwrap_or(now))
        } else {
            None
        };
        self.mic_since = if self.mic_error.is_some() {
            Some(self.mic_since.unwrap_or(now))
        } else {
            None
        };
        let (output_problem, tell_output) = self.output.update(
            match status {
                Status::Reconnecting { error } => Some(format!("No sound: {error}")),
                _ => None,
            },
            now,
        );
        let (mic_problem, tell_mic) = self.mic.update(
            self.mic_error.as_ref().map(|e| format!("Mic off: {e}")),
            now,
        );
        self.output_shown = output_problem.is_some();
        self.mic_shown = mic_problem.is_some();

        let target = match status {
            Status::Running { output } => Some(output.clone()),
            Status::Stopped => None,
            Status::Reconnecting { .. } if output_problem.is_some() => None,
            Status::Reconnecting { .. } => self.playing_on.clone(), // a hiccup, not an absence
        };
        let mut action = None;
        self.deferred = false;
        if target != self.playing_on {
            match target {
                Some(output) if ready => {
                    self.playing_on = Some(output.clone());
                    action = Some(Action::Running(output));
                }
                Some(_) => self.deferred = true,
                None => {
                    self.playing_on = None;
                    action = Some(Action::Away);
                }
            }
        }
        let mut tell = Vec::new();
        for (problem, told) in [(&output_problem, tell_output), (&mic_problem, tell_mic)] {
            if let (true, Some(problem)) = (told, problem) {
                tell.push(problem.clone());
            }
        }
        Step {
            action,
            tell,
            problems: [output_problem, mic_problem]
                .into_iter()
                .flatten()
                .collect(),
        }
    }
}

type Store = Handback<PwDefaults, AtomicStore>;

/// `handback.json` through `paths::write_atomic` (0600, fsync, rename): a crash while writing leaves the
/// old file, never a torn one. The shared `FileStore` writes in place.
struct AtomicStore(PathBuf);

impl SavedStore for AtomicStore {
    fn load(&self) -> Saved {
        std::fs::read_to_string(&self.0)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }
    fn save(&self, saved: &Saved) {
        let text = serde_json::to_string(saved).unwrap_or_default();
        if let Err(e) = crate::paths::write_atomic(&self.0, text.as_bytes()) {
            log::warn!("couldn't remember where the default output belongs: {e}");
        }
    }
}

/// The impure part: the tracker, what the engine said last, and the handles it acts through.
struct Follower {
    tracker: RefCell<Tracker>,
    status: RefCell<Status>,
    handback: Store,
    tooltip: RefCell<Vec<String>>,
    /// Re-entrancy guard: `evaluate` writes metadata, which can echo straight back into an observer.
    busy: Cell<bool>,
}

thread_local! {
    static FOLLOW: RefCell<Option<Rc<Follower>>> = const { RefCell::new(None) };
}

fn with_follow(f: impl FnOnce(&Rc<Follower>)) {
    if let Some(follower) = FOLLOW.with(|c| c.borrow().clone()) {
        f(&follower);
    }
}

impl Follower {
    fn main_id() -> String {
        format!("{ID_PREFIX}{}", cx().instance.node_name("main"))
    }

    /// Our channel sinks, as device ids: what `hand_back` moves the default away from.
    /// Main's Virtual surround sink counts: the default may sit on it (`retarget`).
    fn ours() -> Vec<String> {
        crate::pw::routing::our_sinks(&lock(&cx().pw.graph))
    }

    /// Main's Virtual surround turned on or off (or its sink came or went) while the engine plays: the
    /// default follows, so every app that follows it gets the surround (or loses it). Only when the
    /// default is Main or its surround now: a default the user moved elsewhere is theirs.
    fn retarget(&self) {
        if self.tracker.borrow().playing_on().is_none() {
            return;
        }
        let cx = cx();
        let main = cx.instance.node_name("main");
        let surround = crate::pw::spatial::node_names(cx.instance, DeviceRole::Main).0;
        let want = {
            let g = lock(&cx.pw.graph);
            let on = crate::pw::spatial::sink_name(DeviceRole::Main).is_some()
                && g.node_by_name(&surround).is_some_and(|n| n.is_sink());
            let want = if on { &surround } else { &main };
            let current = g
                .defaults
                .pending_sink
                .as_ref()
                .or(g.defaults.configured_sink.as_ref())
                .or(g.defaults.sink.as_ref());
            match current {
                Some(c) if (*c == main || *c == surround) && c != want => want.clone(),
                _ => return,
            }
        };
        log::info!("default output: Main's virtual surround changed, moving to {want}");
        if let Err(e) = PwDefaults::new().set(Role::Console, &format!("{ID_PREFIX}{want}")) {
            log::warn!("default output: {e}");
        }
    }

    fn ready(&self) -> bool {
        let cx = cx();
        let g = lock(&cx.pw.graph);
        // `main` too: `take_back` needs it, and a `moved_to` must wait for it, not be dropped.
        let main = Self::main_id();
        g.defaults.bound
            && g.defaults.sink.is_some()
            && g.node_by_name(main.strip_prefix(ID_PREFIX).unwrap_or(&main))
                .is_some()
    }

    fn evaluate(&self, now: Instant) {
        if self.busy.replace(true) {
            return;
        }
        let status = self.status.borrow().clone();
        let step = self.tracker.borrow_mut().step(&status, self.ready(), now);
        self.act(step);
        self.busy.set(false);
    }

    fn act(&self, step: Step) {
        let cx = cx();
        match step.action {
            Some(Action::Running(output)) => {
                // `ready` has seen to it that `main` exists.
                log::info!("engine plays on {output}");
                self.handback.running(&output, Some(&Self::main_id()));
                self.retarget();
            }
            Some(Action::Away) => {
                log::info!("engine is away");
                if let Err(e) = crate::pw::routing::release_ours() {
                    log::debug!("release on stop: {e}");
                }
                self.handback.away(&Self::ours());
            }
            None => {}
        }
        for problem in &step.tell {
            log::warn!("telling the user: {problem}");
            if let Some(desktop) = cx.desktop() {
                desktop.notify(NAME, problem);
            }
        }
        let lines: Vec<String> = std::iter::once(NAME.to_string())
            .chain(step.problems)
            .collect();
        if *self.tooltip.borrow() != lines
            && let Some(desktop) = cx.desktop()
        {
            desktop.tooltip(&lines);
            *self.tooltip.borrow_mut() = lines;
        }
    }

    /// The iteration hook: when a young failure turns old, look again; the loop sleeps until then.
    fn tick(&self) -> Option<Instant> {
        let now = Instant::now();
        // The mic's error is set and cleared on this loop (its retry timer wakes it), so a look after
        // every iteration sees every change without a wakeup of its own.
        let mic = crate::pw::mic::get().and_then(|m| m.snapshot().1);
        let changed = self.tracker.borrow().mic_error() != mic.as_deref();
        if changed {
            self.tracker.borrow_mut().set_mic_error(mic);
        }
        let due = self.tracker.borrow().deadline();
        if changed || due.is_some_and(|d| d <= now) {
            self.evaluate(now);
        }
        self.tracker.borrow().deadline().filter(|d| *d > now)
    }
}

/// Start-up (plan §4): `daemon::startup` calls it once, in order, after the registry roundtrips.
pub fn start(cx: &Rc<Daemon>) -> Result<(), String> {
    let engine = cx.engine().ok_or("no engine: the output is not followed")?;
    let _ = crate::paths::ensure_parent(&cx.paths.handback());
    crate::paths::sweep_temps(&cx.paths.handback());
    let follower = Rc::new(Follower {
        tracker: RefCell::default(),
        status: RefCell::new(Status::Stopped),
        handback: Handback {
            defaults: PwDefaults::new(),
            store: AtomicStore(cx.paths.handback()),
        },
        tooltip: RefCell::new(vec![NAME.to_string()]),
        busy: Cell::new(false),
    });
    FOLLOW.with(|c| *c.borrow_mut() = Some(follower.clone()));

    // Quit: the default goes back (the apps were released in the `Apps` stage). Not on session end.
    cx.on_exit(ExitStage::Defaults, |reason| {
        if reason == ExitReason::Quit {
            with_follow(|f| f.handback.away(&Follower::ours()));
        }
    });
    cx.on_iteration({
        let follower = follower.clone();
        move || follower.tick()
    });
    // WirePlumber's default arriving late is what a deferred `Running` waits for.
    cx.pw.observe(|ev| {
        let metadata = matches!(
            ev,
            Event::Added {
                kind: Kind::Node,
                ..
            } | Event::MetadataBound(Which::Default)
                | Event::Metadata {
                    which: Which::Default,
                    change: Change::Defaults,
                }
        );
        if metadata && let Some(cx) = try_cx() {
            let deferred = FOLLOW.with(|c| {
                c.borrow()
                    .as_ref()
                    .is_some_and(|f| f.tracker.borrow().deferred())
            });
            if deferred {
                cx.main.post(|| {
                    with_follow(|f| f.evaluate(Instant::now()));
                });
            }
        }
    });
    // Main's surround sink coming or going moves the default with it.
    cx.pw.observe(|ev| {
        let Some(cx) = try_cx() else { return };
        let ours = |n: &crate::pw::registry::Node| n.name.ends_with("-surround.main");
        let relevant = match ev {
            Event::Added {
                kind: Kind::Node,
                id,
            }
            | Event::Info {
                kind: Kind::Node,
                id,
            } => lock(&cx.pw.graph).nodes.get(id).is_some_and(ours),
            Event::Removed(crate::pw::registry::Entry::Node(n)) => ours(n),
            _ => false,
        };
        if relevant {
            with_follow(|f| f.retarget());
        }
    });
    // The engine thread tells the main loop; nothing is polled.
    let main = cx.main.clone();
    engine.on_status(Box::new(move |status| {
        let status = status.clone();
        main.post(move || {
            with_follow(|f| {
                *f.status.borrow_mut() = status;
                // The window re-reads `snapshot` on this (no polling); a no-op without a window.
                crate::ipc::emit("status", &serde_json::Value::Null);
                f.evaluate(Instant::now());
            });
        });
    }));
    // What happened before the listener existed (the restored plan may already play).
    *follower.status.borrow_mut() = engine.status();
    follower.evaluate(Instant::now());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn running(o: &str) -> Status {
        Status::Running { output: o.into() }
    }
    fn failing(e: &str) -> Status {
        Status::Reconnecting { error: e.into() }
    }

    #[test]
    fn running_takes_back_and_stopped_hands_back() {
        let (mut t, now) = (Tracker::default(), Instant::now());
        assert_eq!(t.step(&Status::Stopped, true, now), Step::default());
        let s = t.step(&running("pw:hp"), true, now);
        assert_eq!(s.action, Some(Action::Running("pw:hp".into())));
        assert_eq!(
            t.step(&running("pw:hp"), true, now).action,
            None,
            "no change"
        );
        assert_eq!(
            t.step(&running("pw:spk"), true, now).action,
            Some(Action::Running("pw:spk".into())),
            "failed over: the fallback moves"
        );
        assert_eq!(
            t.step(&Status::Stopped, true, now).action,
            Some(Action::Away)
        );
        assert_eq!(t.step(&Status::Stopped, true, now).action, None);
    }

    #[test]
    fn a_hiccup_changes_nothing_but_a_long_outage_hands_back_and_tells_once() {
        let (mut t, t0) = (Tracker::default(), Instant::now());
        t.step(&running("pw:hp"), true, t0);
        let s = t.step(&failing("gone"), true, t0 + Duration::from_secs(1));
        assert_eq!(s, Step::default(), "a hiccup says and does nothing");
        assert_eq!(
            t.deadline(),
            Some(t0 + Duration::from_secs(1) + HICCUP),
            "asks to be looked at again, once"
        );
        let s = t.step(&failing("gone"), true, t0 + Duration::from_secs(1) + HICCUP);
        assert_eq!(s.action, Some(Action::Away));
        assert_eq!(s.tell, ["No sound: gone"]);
        assert_eq!(s.problems, ["No sound: gone"]);
        assert_eq!(t.deadline(), None, "no timer once it has been shown");
        let s = t.step(&failing("gone"), true, t0 + HICCUP * 3);
        assert_eq!((s.action, s.tell.len()), (None, 0), "told once");
        assert_eq!(s.problems.len(), 1, "but still in the tooltip");
        // It comes back.
        let s = t.step(&running("pw:hp"), true, t0 + HICCUP * 4);
        assert_eq!(s.action, Some(Action::Running("pw:hp".into())));
        assert!(s.problems.is_empty());
    }

    #[test]
    fn a_hiccup_that_recovers_never_moves_the_default() {
        let (mut t, t0) = (Tracker::default(), Instant::now());
        t.step(&running("pw:hp"), true, t0);
        t.step(&failing("x"), true, t0 + Duration::from_secs(2));
        let s = t.step(&running("pw:hp"), true, t0 + Duration::from_secs(5));
        assert_eq!(s, Step::default());
        assert_eq!(t.deadline(), None);
    }

    #[test]
    fn running_waits_for_wireplumbers_default() {
        let (mut t, now) = (Tracker::default(), Instant::now());
        assert_eq!(t.step(&running("pw:hp"), false, now).action, None);
        assert!(t.deferred());
        let s = t.step(&running("pw:hp"), true, now);
        assert_eq!(s.action, Some(Action::Running("pw:hp".into())));
        assert!(!t.deferred());
        // Stopping before it was ready is nothing to hand back.
        let mut t = Tracker::default();
        t.step(&running("pw:hp"), false, now);
        assert_eq!(t.step(&Status::Stopped, false, now).action, None);
    }

    #[test]
    fn the_mic_is_followed_the_same_way() {
        let (mut t, t0) = (Tracker::default(), Instant::now());
        t.set_mic_error(Some("no source".into()));
        assert_eq!(t.step(&Status::Stopped, true, t0), Step::default());
        assert_eq!(t.deadline(), Some(t0 + HICCUP));
        let s = t.step(&Status::Stopped, true, t0 + HICCUP);
        assert_eq!(s.tell, ["Mic off: no source"]);
        t.set_mic_error(None);
        assert!(
            t.step(&Status::Stopped, true, t0 + HICCUP * 2)
                .problems
                .is_empty()
        );
    }
}
