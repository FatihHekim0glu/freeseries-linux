//! S0 (the Slint window's shell): the `status` event. The engine tells us (`on_status`, no thread, no timer) when
//! it starts, stops, loses or regains its output; we forward it to the window, which re-reads nothing and never
//! polls. Payload = the `status` object of `snapshot` (`{state, output?, error?}`).
use std::rc::Rc;

use freeseries::engine::Status;
use serde_json::Value;

use crate::daemon::Daemon;

/// The event data for one engine status (same JSON as `snapshot.status`).
pub fn status_event(s: &Status) -> Value {
    serde_json::to_value(s).unwrap_or(Value::Null)
}

/// Start-up (called by `policy::start`): forward every engine status change to the window.
pub fn start(cx: &Rc<Daemon>) -> Result<(), String> {
    if let Some(engine) = cx.engine() {
        let main = cx.main.clone();
        engine.on_status(Box::new(move |s| {
            let v = status_event(s);
            main.post(move || crate::ipc::emit("status", &v));
        }));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn status_event_matches_snapshot_shape() {
        assert_eq!(status_event(&Status::Stopped), json!({"state": "stopped"}));
        assert_eq!(
            status_event(&Status::Running {
                output: "pw:x".into()
            }),
            json!({"state": "running", "output": "pw:x"})
        );
        assert_eq!(
            status_event(&Status::Reconnecting {
                error: "gone".into()
            }),
            json!({"state": "reconnecting", "error": "gone"})
        );
    }
}
