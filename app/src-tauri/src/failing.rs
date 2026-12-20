//! Following one thing that can fail (the output, the mic) over time. Shared by the Windows shell
//! and `freeseriesd`; it depends on nothing but std.

/// How long a failure may last before it is more than a hiccup: the default is handed back, the
/// tray says so, and Windows shows one notification.
pub const HICCUP: std::time::Duration = std::time::Duration::from_secs(10);

/// One thing that can fail (the output, the mic), followed over time. Failures were found by friends
/// in Discord calls or in the log (2026-11-20: the mic retried a missing headset 1411 times in 47
/// minutes, and the app said nothing).
#[derive(Default)]
pub struct Failing {
    since: Option<std::time::Instant>,
    told: bool,
}

impl Failing {
    /// Takes what is wrong now, if anything. Returns it once it has lasted `HICCUP`, and whether this
    /// is the moment to tell the user (once per failure).
    pub fn update(
        &mut self,
        problem: Option<String>,
        now: std::time::Instant,
    ) -> (Option<String>, bool) {
        let Some(problem) = problem else {
            *self = Failing::default();
            return (None, false);
        };
        if now.duration_since(*self.since.get_or_insert(now)) < HICCUP {
            return (None, false);
        }
        let tell = !self.told;
        self.told = true;
        (Some(problem), tell)
    }
}

#[cfg(test)]
mod tests {
    use super::{Failing, HICCUP};
    use std::time::{Duration, Instant};

    #[test]
    fn a_failure_is_told_once_after_a_hiccup() {
        let (mut f, t) = (Failing::default(), Instant::now());
        let gone = || Some("gone".to_string());
        assert_eq!(f.update(gone(), t), (None, false), "a hiccup says nothing");
        assert_eq!(
            f.update(gone(), t + HICCUP),
            (gone(), true),
            "lasting: shown and told"
        );
        assert_eq!(
            f.update(gone(), t + HICCUP * 2),
            (gone(), false),
            "told once"
        );
        assert_eq!(f.update(None, t + HICCUP * 3), (None, false));
        assert_eq!(
            f.update(gone(), t + HICCUP * 3 + Duration::from_secs(1)),
            (None, false),
            "a new failure starts over"
        );
    }
}
