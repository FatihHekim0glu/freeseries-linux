//! `policy::screen::Machine` (the port of `useScreen`) against a fake clock: the 2 s overlays, the 10 s
//! hands-on time, the minute orbit, away and the send-only-on-change rule.
use freeseriesd::policy::dial::Overlay;
use freeseriesd::policy::screen::*;
use freeseriesd::policy::settings::ScreenMode;

const T0: u64 = 1_800_000_005_000; // 5 s into a minute (1.8e12 ms is a whole minute)

struct Rig {
    m: Machine,
    now: u64,
    frame: Frame,
}
impl Rig {
    fn new() -> Rig {
        Rig {
            m: Machine::new(),
            now: T0,
            frame: Frame::default(),
        }
    }
    fn clock(&self) -> Clock {
        // The idle frame draws the local time; any fixed one will do for the machine.
        Clock {
            ms: self.now,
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
