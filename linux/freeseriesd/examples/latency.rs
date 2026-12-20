//! Added latency of a processing graph: plays a train of clicks into a sink and records TWO taps in ONE capture
//! stream (tap A = before the processing node, tap B = after it), so both are sample-aligned by construction.
//! The lag of B behind A, per click, is what the processing adds. Linux counterpart of examples/latency.rs (WASAPI
//! timestamps and a cpal loopback are not needed: PipeWire can link any monitor into any capture port).
//!
//! Run inside the sandbox, for example against the stand-in (see NOTES.md):
//!   cargo run --release --example latency -- --play-to fsx.media --ref fsx.media --out test.speakers --quantum 1024
//!
//!   --play-to NODE    sink the clicks are played into (target of pw-cat)
//!   --ref NODE        tap A node (its monitor_FL / capture_FL port)       default: same as --play-to
//!   --out NODE        tap B node: "after the processing node"
//!   --clicks N        default 12      --spacing-ms M  default 500
//!   --latency S       stream latency in samples for the player and recorder (default 1024: pw-cat's default of
//!                     100 ms would force quantum 2048, plan correction C7)
//!   --quantum Q       only used to print the result in quanta (the wrapper reads it from pw-dump)
//!   --max-quanta X    exit 1 when the median exceeds X quanta (WP30: "1 quantum or less" -> 1.0)
//!   --expect-ms E [--tol-ms T]   exit 1 unless |median - E| <= T (default T 0.25): known-answer self-check
#[cfg(target_os = "linux")]
mod support;

#[cfg(target_os = "linux")]
fn main() {
    imp::main()
}

/// Compiles to nothing on other systems (plan 5.1).
#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
mod imp {
    use crate::support::{audio, pw};
    use std::process::Stdio;

    fn arg(name: &str) -> Option<String> {
        let a: Vec<String> = std::env::args().collect();
        a.iter()
            .position(|x| x == name)
            .and_then(|i| a.get(i + 1).cloned())
    }

    pub fn main() {
        if let Err(e) = run() {
            eprintln!("latency: {e}");
            std::process::exit(2);
        }
    }

    fn run() -> Result<(), String> {
        pw::guard_live()?;
        let play_to = arg("--play-to")
            .ok_or("usage: latency --play-to NODE [--ref NODE] --out NODE [options]")?;
        let ref_node = arg("--ref").unwrap_or_else(|| play_to.clone());
        let out_node = arg("--out").ok_or("--out NODE required")?;
        let clicks: usize = arg("--clicks")
            .map_or(Ok(12), |s| s.parse())
            .map_err(|_| "--clicks")?;
        let spacing_ms: usize = arg("--spacing-ms")
            .map_or(Ok(500), |s| s.parse())
            .map_err(|_| "--spacing-ms")?;
        let lat = arg("--latency").unwrap_or_else(|| "1024".into());
        let rate = 48000usize;
        let spacing = rate * spacing_ms / 1000;

        let a = pw::tap_port(&ref_node).ok_or(format!("no tap port on {ref_node} (pw-link -o)"))?;
        let b = pw::tap_port(&out_node).ok_or(format!("no tap port on {out_node} (pw-link -o)"))?;

        let tmp = std::env::temp_dir().join(format!("fsm-lat-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
        let (train, starts) = audio::click_train(clicks, spacing, rate, rate);
        let click_wav = tmp.join("click.wav");
        std::fs::write(&click_wav, audio::wav_f32_bytes(rate as u32, 1, &train))
            .map_err(|e| e.to_string())?;
        let rec_wav = tmp.join("rec.wav");
        let samples = train.len() + rate; // the recorder also covers the player's start-up

        let mut rec = pw::spawn(
            "pw-record",
            &[
                "--format".into(),
                "f32".into(),
                "--rate".into(),
                "48000".into(),
                "--channels".into(),
                "2".into(),
                "--channel-map".into(),
                "FL,FR".into(),
                "--latency".into(),
                lat.clone(),
                "-P".into(),
                "{ node.name=fsm.rec node.autoconnect=false }".into(),
                "-n".into(),
                samples.to_string(),
                rec_wav.to_string_lossy().into_owned(),
            ],
            Stdio::null(),
            Stdio::null(),
        )?;
        if !pw::wait_port("fsm.rec:input_FL", "-i", 10) {
            let _ = rec.kill();
            return Err("recorder ports did not appear".into());
        }
        pw::link(&a, "fsm.rec:input_FL")?;
        pw::link(&b, "fsm.rec:input_FR")?;

        let mut player = pw::spawn(
            "pw-cat",
            &[
                "-p".into(),
                "--latency".into(),
                lat,
                "-P".into(),
                "{ node.name=fsm.click }".into(),
                "--target".into(),
                play_to.clone(),
                click_wav.to_string_lossy().into_owned(),
            ],
            Stdio::null(),
            Stdio::null(),
        )?;
        let _ = player.wait();
        // pw-record exits 1 when -n stops it (verified, pipewire 1.6.12): judge the recording by its length, not the status.
        let _ = rec.wait().map_err(|e| e.to_string())?;

        let w = audio::parse_wav(&std::fs::read(&rec_wav).map_err(|e| e.to_string())?)?;
        if w.channels != 2 || w.data.len() / 2 < samples * 9 / 10 {
            return Err(format!(
                "short recording: {} of {samples} frames",
                w.data.len() / 2
            ));
        }
        let (ca, cb) = (w.channel(0), w.channel(1));
        let _ = std::fs::remove_dir_all(&tmp);
        let onsets = audio::find_onsets(&ca, 0.02, rate / 20);
        println!(
            "tap A {a}   tap B {b}   clicks played {clicks}, heard on A {}",
            onsets.len()
        );
        // The player's start-up offset is unknown, but the clicks stay `spacing` apart: only the A onsets matter.
        let _ = starts;
        let mut lags = vec![];
        for on in onsets {
            match audio::click_lag(&ca, &cb, on, 64, 384, rate / 10) {
                Some((lag, q)) if q > 2.0 => {
                    lags.push(lag / rate as f64 * 1000.0);
                    println!(
                        "  click at {:.3}s: B - A = {:.3} ms (peak {q:.1}x)",
                        on as f64 / rate as f64,
                        lags.last().unwrap()
                    );
                }
                _ => println!(
                    "  click at {:.3}s: no confident match",
                    on as f64 / rate as f64
                ),
            }
        }
        if lags.len() < clicks.div_ceil(2) {
            return Err(format!("only {} of {clicks} clicks measured", lags.len()));
        }
        let mut s = lags.clone();
        s.sort_by(f64::total_cmp);
        let median = s[s.len() / 2];
        let (min, max) = (s[0], s[s.len() - 1]);
        let quantum: Option<f64> = arg("--quantum").and_then(|q| q.parse().ok());
        let quanta = quantum.map(|q| median / (q / rate as f64 * 1000.0));
        println!(
            "added latency (B behind A): median {median:.3} ms  min {min:.3}  max {max:.3}  n={}{}",
            s.len(),
            quanta.map_or(String::new(), |q| format!(
                "  = {q:.2} quanta of {} samples",
                quantum.unwrap()
            ))
        );
        println!(
            "LATENCY median_ms={median:.3} min_ms={min:.3} max_ms={max:.3} n={}{}",
            s.len(),
            quanta.map_or(String::new(), |q| format!(" quanta={q:.3}"))
        );
        let mut fail = false;
        if let (Some(x), Some(q)) = (
            arg("--max-quanta").and_then(|s| s.parse::<f64>().ok()),
            quanta,
        ) {
            if q > x + 1e-6 {
                println!("FAIL median {q:.2} quanta > {x}");
                fail = true;
            } else {
                println!("ok   median {q:.2} quanta <= {x}");
            }
        }
        if let Some(e) = arg("--expect-ms").and_then(|s| s.parse::<f64>().ok()) {
            let t = arg("--tol-ms")
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.25);
            if (median - e).abs() > t {
                println!("FAIL median {median:.3} ms is not {e} +- {t} ms");
                fail = true;
            } else {
                println!("ok   median {median:.3} ms is {e} +- {t} ms");
            }
        }
        if fail {
            std::process::exit(1);
        }
        Ok(())
    }
}
