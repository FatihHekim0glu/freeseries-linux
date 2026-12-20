//! `policy::screen::Machine` (the port of `useScreen`) against a fake clock: the 2 s overlays, the 10 s
//! hands-on time, the minute orbit, away and the send-only-on-change rule.
use freeseriesd::policy::dial::Overlay;
use freeseriesd::policy::screen::*;
use freeseriesd::policy::settings::ScreenMode;
use std::time::{Duration, Instant};

const T0: u64 = 1_800_000_005_000; // 5 s into a minute (1.8e12 ms is a whole minute)

struct Rig {
    m: Machine,
    now: u64,
    /// Wall clock minus the monotonic one (the system clock stepping moves only this).
    skew: u64,
    frame: Frame,
}
impl Rig {
    fn new() -> Rig {
        Rig {
            m: Machine::new(),
            now: T0,
            skew: 0,
            frame: Frame::default(),
        }
    }
    fn clock(&self) -> Clock {
        // The idle frame draws the local time; any fixed one will do for the machine.
        Clock {
            ms: self.now,
            wall_ms: self.now.wrapping_add(self.skew),
            hour: 12,
            minute: ((self.now / 60_000) % 60) as u8,
        }
    }
    fn step(&mut self, i: &Inputs) -> Out {
        let c = self.clock();
        self.m.step(c, i, &mut self.frame)
    }
    /// Advances to the machine's own deadline and steps there; returns the output.
    fn tick(&mut self, i: &Inputs) -> Out {
        self.now = self.m.deadline().expect("a timer is armed");
        self.step(i)
    }
}

fn base() -> Inputs<'static> {
    Inputs {
        live: true,
        mode: ScreenMode::Ours,
        shift: true,
        idle_minutes: 5.0,
        dial: Some((0.5, 0.5)),
        activity: 0,
        volume: None,
        battery: Some(0.8),
        online: true,
        balance: Some(Overlay {
            value: 0.0,
            left: "Game",
            right: "Chat",
        }),
        sound: "Flat",
        away: false,
    }
}

fn idle_at(ms: u64, shift: bool) -> Frame {
    let mut f = Frame::default();
    let orbit = if shift {
        ORBIT[((ms / 60_000) % 8) as usize]
    } else {
        (0, 0)
    };
    idle_frame(
        &mut f,
        12,
        ((ms / 60_000) % 60) as u8,
        Some(0.8),
        "Flat",
        orbit,
    );
    f
}

#[test]
fn first_look_sends_our_idle_screen_and_then_nothing_until_the_minute() {
    let mut r = Rig::new();
    assert_eq!(r.step(&base()), Out::Draw);
    assert!(r.frame == idle_at(T0, true));
    // Same inputs, same time: nothing.
    assert_eq!(r.step(&base()), Out::Nothing);
    // The timer is the next minute edge plus 50 ms.
    assert_eq!(r.m.deadline(), Some(T0 - 5_000 + 60_000 + 50));
}

#[test]
fn the_screen_moves_one_orbit_step_a_minute() {
    let mut r = Rig::new();
    r.step(&base());
    let mut seen = vec![];
    for _ in 0..9 {
        assert_eq!(r.tick(&base()), Out::Draw);
        assert!(r.frame == idle_at(r.now, true));
        seen.push(ORBIT[((r.now / 60_000) % 8) as usize]);
    }
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 8, "all eight steps are visited");
}

#[test]
fn without_shift_the_minute_changes_only_the_clock() {
    let mut i = base();
    i.shift = false;
    let mut r = Rig::new();
    r.step(&i);
    assert_eq!(r.tick(&i), Out::Draw);
    assert!(r.frame == idle_at(r.now, false));
}

#[test]
fn the_balance_overlay_lasts_two_seconds_after_the_dial_stopped() {
    let mut r = Rig::new();
    r.step(&base());
    r.now += 3_000;
    let mut i = base();
    i.dial = Some((0.6, 0.5));
    i.balance = Some(Overlay {
        value: -0.1,
        left: "Game",
        right: "Chat",
    });
    assert_eq!(r.step(&i), Out::Draw);
    let mut want = Frame::default();
    balance_frame(&mut want, -0.1, "Game", "Chat");
    assert!(r.frame == want);
    // Still turning 1 s later: the overlay is extended from the last turn.
    r.now += 1_000;
    i.dial = Some((0.7, 0.5));
    i.balance = Some(Overlay {
        value: -0.2,
        left: "Game",
        right: "Chat",
    });
    assert_eq!(r.step(&i), Out::Draw);
    assert_eq!(r.m.deadline(), Some(r.now + 2_000));
    // Two seconds after the last turn: our idle screen again.
    assert_eq!(r.tick(&i), Out::Draw);
    assert_eq!(r.now, T0 + 3_000 + 1_000 + 2_000);
    assert!(r.frame == idle_at(r.now, true));
}

#[test]
fn the_first_dial_reading_is_not_a_turn() {
    let mut r = Rig::new();
    r.step(&base());
    assert!(r.frame == idle_at(T0, true));
}

#[test]
fn like_the_window_the_first_volume_reading_counts_as_a_change() {
    // useScreen starts with `seen.volume = null`: a volume that is already there is shown for 2 s.
    let mut i = base();
    i.volume = Some(0.4);
    let mut r = Rig::new();
    assert_eq!(r.step(&i), Out::Draw);
    let mut want = Frame::default();
    volume_frame(&mut want, 0.4f32 as f64);
    assert!(r.frame == want);
    assert_eq!(r.tick(&i), Out::Draw);
    assert!(r.frame == idle_at(r.now, true));
}

#[test]
fn no_balance_overlay_without_a_balance() {
    let mut r = Rig::new();
    let mut i = base();
    r.step(&i);
    r.now += 1_000;
    i.dial = Some((0.9, 0.1));
    i.balance = None;
    r.step(&i);
    assert!(
        r.frame == idle_at(T0, true),
        "the dial is not driving anything: nothing to show"
    );
}

#[test]
fn the_volume_overlay_shows_in_our_modes_and_the_latest_knob_wins() {
    let mut r = Rig::new();
    r.step(&base());
    r.now += 1_000;
    let mut i = base();
    i.volume = Some(0.55);
    assert_eq!(r.step(&i), Out::Draw);
    let mut want = Frame::default();
    volume_frame(&mut want, 0.55f32 as f64);
    assert!(r.frame == want);
    // The dial turns later than the volume: the balance takes over.
    r.now += 500;
    i.dial = Some((0.2, 0.5));
    i.balance = Some(Overlay {
        value: 0.3,
        left: "Game",
        right: "Chat",
    });
    r.step(&i);
    let mut want = Frame::default();
    balance_frame(&mut want, 0.3, "Game", "Chat");
    assert!(r.frame == want);
    // And the volume knob later again: the volume.
    r.now += 500;
    i.volume = Some(0.6);
    r.step(&i);
    let mut want = Frame::default();
    volume_frame(&mut want, 0.6f32 as f64);
    assert!(r.frame == want);
}

#[test]
fn in_stock_mode_the_device_shows_its_own_volume_and_gets_the_display_back() {
    let mut i = base();
    i.mode = ScreenMode::Stock;
    let mut r = Rig::new();
    assert_eq!(r.step(&i), Out::Release);
    assert_eq!(r.step(&i), Out::Nothing, "released once");
    r.now += 1_000;
    i.volume = Some(0.9);
    assert_eq!(r.step(&i), Out::Nothing, "no volume overlay in stock mode");
    // The dial overlay is ours in every mode.
    r.now += 1_000;
    i.dial = Some((0.1, 0.5));
    i.balance = Some(Overlay {
        value: 0.4,
        left: "Game",
        right: "Chat",
    });
    assert_eq!(r.step(&i), Out::Draw);
    assert_eq!(
        r.tick(&i),
        Out::Nothing,
        "the volume's own timer: the same balance frame"
    );
    assert_eq!(r.tick(&i), Out::Release, "and then the device again");
    assert_eq!(r.m.deadline(), None, "stock mode asks for no timer");
}

#[test]
fn something_at_the_device_keeps_its_own_screen_for_ten_seconds() {
    let mut r = Rig::new();
    r.step(&base());
    r.now += 2_000;
    let mut i = base();
    i.activity = 1;
    assert_eq!(r.step(&i), Out::Release);
    assert_eq!(r.m.deadline(), Some(r.now + 10_000));
    let at = r.now;
    assert_eq!(r.tick(&i), Out::Draw);
    assert_eq!(r.now, at + 10_000);
    assert!(r.frame == idle_at(r.now, true));
    // More activity while it is held extends it.
    i.activity = 2;
    assert_eq!(r.step(&i), Out::Release);
}

#[test]
fn off_and_away_are_dark_and_stay_dark_without_a_timer() {
    let mut i = base();
    i.mode = ScreenMode::Off;
    let mut r = Rig::new();
    assert_eq!(r.step(&i), Out::Draw);
    assert!(r.frame == Frame::default());
    assert_eq!(r.m.deadline(), None);

    let mut r = Rig::new();
    r.step(&base());
    let mut i = base();
    i.away = true;
    assert_eq!(r.step(&i), Out::Draw);
    assert!(r.frame == Frame::default());
    // Back at the keyboard: the screen returns at once.
    assert_eq!(r.step(&base()), Out::Draw);
    assert!(r.frame == idle_at(r.now, true));
}

#[test]
fn a_dark_frame_after_a_dark_frame_is_not_sent_again() {
    let mut i = base();
    i.mode = ScreenMode::Off;
    let mut r = Rig::new();
    r.step(&i);
    r.now += 1_000;
    i.battery = Some(0.7); // a dependency that changed, a frame that did not
    assert_eq!(r.step(&i), Out::Nothing);
}

#[test]
fn a_failed_send_is_sent_again_at_the_next_look() {
    let mut r = Rig::new();
    assert_eq!(r.step(&base()), Out::Draw);
    r.m.failed();
    r.now += 60_000;
    assert_eq!(r.tick(&base()), Out::Draw);
    let mut r = Rig::new();
    let mut s = base();
    s.mode = ScreenMode::Stock;
    assert_eq!(r.step(&s), Out::Release);
    r.m.failed();
    s.sound = "Bass";
    assert_eq!(r.step(&s), Out::Release);
}

#[test]
fn a_headset_that_comes_back_gets_the_screen_again() {
    let mut r = Rig::new();
    assert_eq!(r.step(&base()), Out::Draw);
    let mut gone = base();
    gone.live = false;
    gone.online = false;
    assert_eq!(r.step(&gone), Out::Nothing);
    assert_eq!(r.m.deadline(), None, "no display: no timer");
    assert_eq!(
        r.step(&base()),
        Out::Draw,
        "the same frame as before is sent again"
    );
}

#[test]
fn battery_shows_only_while_the_headset_is_online() {
    let mut i = base();
    i.online = false;
    let mut r = Rig::new();
    r.step(&i);
    let mut want = Frame::default();
    idle_frame(
        &mut want,
        12,
        ((T0 / 60_000) % 60) as u8,
        None,
        "Flat",
        ORBIT[((T0 / 60_000) % 8) as usize],
    );
    assert!(r.frame == want);
}

#[test]
fn a_look_with_nothing_changed_and_no_timer_due_does_nothing() {
    let mut r = Rig::new();
    r.step(&base());
    for _ in 0..100 {
        r.now += 100;
        assert_eq!(r.step(&base()), Out::Nothing);
    }
}

fn balance_of(v: f64) -> Option<Overlay<'static>> {
    Some(Overlay {
        value: v,
        left: "Game",
        right: "Chat",
    })
}

#[test]
fn a_dial_and_a_volume_change_in_the_same_step_show_the_balance() {
    // dial_at == volume_at: `>=` gives the balance (the window's `dialAt >= volumeAt`).
    let mut r = Rig::new();
    r.step(&base());
    r.now += 1_000;
    let mut i = base();
    i.dial = Some((0.1, 0.5));
    i.balance = balance_of(0.4);
    i.volume = Some(0.3);
    assert_eq!(r.step(&i), Out::Draw);
    let mut want = Frame::default();
    balance_frame(&mut want, 0.4, "Game", "Chat");
    assert!(r.frame == want);
}

#[test]
fn a_volume_that_goes_away_does_not_cut_the_balance_overlay_short() {
    let mut r = Rig::new();
    let mut i = base();
    i.volume = Some(0.5);
    r.step(&i); // the volume overlay, from T0
    r.now += 1_000;
    i.dial = Some((0.2, 0.5));
    i.balance = balance_of(0.1);
    r.step(&i); // the dial turned: the balance
    let mut want = Frame::default();
    balance_frame(&mut want, 0.1, "Game", "Chat");
    r.now += 500;
    i.volume = None; // Some -> None, 0.5 s after the turn: not a volume change
    assert_eq!(
        r.step(&i),
        Out::Nothing,
        "the same balance frame, not sent again"
    );
    assert!(r.frame == want, "still the balance, not the idle screen");
}

#[test]
fn a_backward_step_of_the_wall_clock_does_not_stretch_the_timers() {
    let mut r = Rig::new();
    let mut i = base();
    i.volume = Some(0.5);
    r.step(&i);
    assert_eq!(r.m.deadline(), Some(T0 + 2_000));
    // The system clock jumps back an hour: the 2 s are still 2 s.
    r.now += 2_000;
    r.skew = 0u64.wrapping_sub(3_600_000);
    assert_eq!(r.step(&i), Out::Draw);
    assert!(r.frame != Frame::default());
    // The minute edge is still counted on the wall clock: at most 60.05 s away.
    let wait = r.m.deadline().unwrap() - r.now;
    assert!(wait <= 60_050 && wait > 0);
}

#[test]
fn the_machine_starts_with_no_overlay_even_early_after_boot() {
    // A monotonic clock near 0 must not look like "just now".
    let mut r = Rig::new();
    r.now = 100;
    assert_eq!(r.step(&base()), Out::Draw);
    assert!(r.frame != Frame::default());
}

const MIN5: Option<Duration> = Some(Duration::from_secs(300));

#[test]
fn the_idle_watch_is_for_our_own_screen_only() {
    assert_eq!(want_watch(true, ScreenMode::Ours, 5.0), MIN5);
    assert_eq!(want_watch(true, ScreenMode::Off, 5.0), None);
    assert_eq!(want_watch(true, ScreenMode::Stock, 5.0), None);
    assert_eq!(want_watch(false, ScreenMode::Ours, 5.0), None);
    assert_eq!(want_watch(true, ScreenMode::Ours, 0.0), None);
    assert_eq!(want_watch(true, ScreenMode::Ours, -1.0), None);
    assert_eq!(want_watch(true, ScreenMode::Ours, f64::NAN), None);
}

#[test]
fn a_huge_idle_minutes_never_goes_dark_and_never_panics() {
    for m in [1e20, f64::MAX, f64::INFINITY] {
        assert_eq!(want_watch(true, ScreenMode::Ours, m), None);
    }
}

#[test]
fn a_lost_watch_is_armed_again_and_failures_back_off() {
    let t0 = Instant::now();
    let mut w = WatchState::default();
    assert_eq!(
        w.act(MIN5, false, t0),
        WatchAct::Arm(Duration::from_secs(300))
    );
    // The first arm fails: nothing is recorded, retry in 30 s, then 60 s, ...
    assert!(w.done(WatchAct::Arm(Duration::from_secs(300)), false, t0));
    assert_eq!(
        w.act(MIN5, false, t0 + Duration::from_secs(29)),
        WatchAct::Keep
    );
    let t1 = t0 + Duration::from_secs(30);
    assert_eq!(
        w.act(MIN5, false, t1),
        WatchAct::Arm(Duration::from_secs(300))
    );
    assert!(!w.done(WatchAct::Arm(Duration::from_secs(300)), false, t1));
    assert_eq!(w.retry_at(), Some(t1 + Duration::from_secs(60)));
    // It works: kept while active.
    let t2 = t1 + Duration::from_secs(60);
    assert!(!w.done(WatchAct::Arm(Duration::from_secs(300)), true, t2));
    assert_eq!(w.retry_at(), None);
    assert_eq!(w.act(MIN5, true, t2), WatchAct::Keep);
    // idle.rs retired a broken connection (active() is false, we still remember arming): armed again
    // at once, not never.
    assert_eq!(
        w.act(MIN5, false, t2),
        WatchAct::Arm(Duration::from_secs(300))
    );
    // A new threshold replaces the watch; no threshold disarms.
    let ten = Some(Duration::from_secs(600));
    assert_eq!(
        w.act(ten, true, t2),
        WatchAct::Arm(Duration::from_secs(600))
    );
    assert_eq!(w.act(None, true, t2), WatchAct::Disarm);
    assert!(!w.done(WatchAct::Disarm, true, t2));
    assert_eq!(
        w.act(None, false, t2),
        WatchAct::Keep,
        "idle.rs's own lazy watch is left alone"
    );
}

#[test]
fn the_backoff_tops_out_at_ten_minutes() {
    let t = Instant::now();
    let mut w = WatchState::default();
    for _ in 0..10 {
        w.done(WatchAct::Arm(Duration::from_secs(60)), false, t);
    }
    assert_eq!(w.retry_at(), Some(t + Duration::from_secs(600)));
}

#[test]
fn a_look_steps_on_a_change_of_live_or_away_alone() {
    let mins = MIN5;
    // Nothing changed, nothing due.
    assert_eq!(
        look(true, false, true, mins, 0, false, false),
        (false, false)
    );
    // ReadOnly -> Owner with an unchanged state JSON: only `live` moved.
    assert_eq!(
        look(false, false, true, mins, 0, false, false),
        (false, true)
    );
    // Owner -> ReadOnly.
    assert_eq!(
        look(true, false, false, None, 0, false, false),
        (false, true)
    );
    // Idle crossed the threshold and came back.
    assert_eq!(
        look(true, false, true, mins, 300, false, false),
        (true, true)
    );
    assert_eq!(look(true, true, true, mins, 0, false, false), (false, true));
    // A lost watch reads 0 seconds: away drops, which is a step.
    assert!(look(true, true, true, mins, 0, false, false).1);
    // No watch wanted: never away, whatever the number says.
    assert_eq!(
        look(true, false, true, None, 9_999, false, false),
        (false, false)
    );
    // Dirty or due alone.
    assert!(look(true, false, true, mins, 0, true, false).1);
    assert!(look(true, false, true, mins, 0, false, true).1);
}
