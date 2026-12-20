//! Glitch / soak tone test for a running graph. Plays a continuous quiet 1130 Hz tone into one sink (pw-cat fed over a
//! pipe, phase-continuous) and watches the tap of another node (pw-record over a pipe, linked with pw-link) in 10 ms
//! blocks: a block whose level sags is an underrun, a step in the tone's phase between blocks means samples were
//! dropped or inserted. Steady phase slides (clock drift) pass. Same rules as the Windows examples/soak.rs, 1130 Hz
//! for the same reason (whole-millisecond cuts are whole cycles of 1 kHz).
//!
//!   cargo run --release --example soak -- --play-to fsx.media --tap test.speakers [--seconds 20]
//!
//!   --play-to NODE   sink the tone goes into          --tap NODE   node whose monitor/capture port is analysed
//!   --seconds N      default 20 (2 h = 7200 for the WP30 soak; memory is 8 bytes per 10 ms block)
//!   --latency S      stream latency in samples, default 1024 (pw-cat's 100 ms default forces quantum 2048)
//!   --level L        tone amplitude, default 0.05           --skip-s S   settle time ignored, default 1
//!   --progress S     print a line every S seconds (default 60; 0 = off)
//!   --max-dropouts N / --max-jumps N   exit 1 above these (default 0 / 0)
//!   --tap-pre NODE   a second tap in the SAME capture stream (sample-aligned), normally the media sink's monitor, i.e.
//!                    BEFORE the engine. A glitch that shows there too came from the player or the server, not the
//!                    engine; one that shows only on --tap is the engine's. Printed as PRE ... and SOAK_CLASS.
#![allow(clippy::chunks_exact_to_as_chunks)] // as_chunks needs Rust 1.88, the plan says 1.85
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
    use std::io::{Read, Write};
    use std::process::Stdio;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn arg(name: &str) -> Option<String> {
        let a: Vec<String> = std::env::args().collect();
        a.iter()
            .position(|x| x == name)
            .and_then(|i| a.get(i + 1).cloned())
    }
    fn num<T: std::str::FromStr>(name: &str, d: T) -> Result<T, String> {
        arg(name).map_or(Ok(d), |s| s.parse().map_err(|_| format!("bad {name}")))
    }

    pub fn main() {
        if let Err(e) = run() {
            eprintln!("soak: {e}");
            std::process::exit(2);
        }
    }

    fn run() -> Result<(), String> {
        pw::guard_live()?;
        let play_to =
            arg("--play-to").ok_or("usage: soak --play-to NODE --tap NODE [--seconds N]")?;
        let tap_node = arg("--tap").ok_or("--tap NODE required")?;
        let seconds: u64 = num("--seconds", 20)?;
        let lat: String = num("--latency", "1024".to_string())?;
        let level: f64 = num("--level", 0.05)?;
        let skip_s: usize = num("--skip-s", 1)?;
        let progress: u64 = num("--progress", 60)?;
        let (max_drop, max_jump): (usize, usize) =
            (num("--max-dropouts", 0)?, num("--max-jumps", 0)?);
        let (rate, hz) = (48000u32, 1130.0f64);
        let tap = pw::tap_port(&tap_node).ok_or(format!("no tap port on {tap_node}"))?;
        let pre_node = arg("--tap-pre");
        let pre_tap = match &pre_node {
            Some(n) => Some(pw::tap_port(n).ok_or(format!("no tap port on {n}"))?),
            None => None,
        };
        let chans: usize = if pre_tap.is_some() { 2 } else { 1 };

        let mut rec = pw::spawn(
            "pw-record",
            &[
                "--raw".into(),
                "--format".into(),
                "f32".into(),
                "--rate".into(),
                "48000".into(),
                "--channels".into(),
                chans.to_string(),
                "--channel-map".into(),
                if chans == 2 { "FL,FR" } else { "MONO" }.into(),
                "--latency".into(),
                lat.clone(),
                "-P".into(),
                "{ node.name=fsm.meas node.autoconnect=false }".into(),
                "-".into(),
            ],
            Stdio::null(),
            Stdio::piped(),
        )?;
        let (p_post, p_pre) = if chans == 2 {
            ("fsm.meas:input_FL", "fsm.meas:input_FR")
        } else {
            ("fsm.meas:input_MONO", "")
        };
        if !pw::wait_port(p_post, "-i", 10) {
            let _ = rec.kill();
            return Err("recorder port did not appear".into());
        }
        pw::link(&tap, p_post)?;
        if let Some(pre) = &pre_tap {
            pw::link(pre, p_pre)?;
        }

        let mut play = pw::spawn(
            "pw-cat",
            &[
                "-p".into(),
                "--raw".into(),
                "--format".into(),
                "f32".into(),
                "--rate".into(),
                "48000".into(),
                "--channels".into(),
                "1".into(),
                "--latency".into(),
                lat,
                "-P".into(),
                "{ node.name=fsm.tone }".into(),
                "--target".into(),
                play_to.clone(),
                "-".into(),
            ],
            Stdio::piped(),
            Stdio::null(),
        )?;
        let stop = Arc::new(AtomicBool::new(false));
        let mut stdin = play.stdin.take().unwrap();
        let st = stop.clone();
        let writer = std::thread::spawn(move || {
            let w = std::f64::consts::TAU * hz / rate as f64;
            let (mut n, mut buf) = (0u64, vec![0u8; 4096 * 4]);
            while !st.load(Ordering::Relaxed) {
                for c in buf.chunks_exact_mut(4) {
                    c.copy_from_slice(
                        &((level * (w * (n % 480_000_000) as f64).sin()) as f32).to_le_bytes(),
                    );
                    n += 1;
                }
                if stdin.write_all(&buf).is_err() {
                    break;
                }
            }
        });

        let mut out = rec.stdout.take().unwrap();
        let mut tb = audio::ToneBlocks::new(hz, rate);
        let mut tb_pre = audio::ToneBlocks::new(hz, rate);
        let (mut buf, mut carry, mut samples) = (vec![0u8; 16384], Vec::<u8>::new(), 0u64);
        let total = seconds * rate as u64;
        let mut next_report = progress;
        let t0 = std::time::Instant::now();
        while samples < total {
            let n = out.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            carry.extend_from_slice(&buf[..n]);
            let fb = 4 * chans;
            let whole = carry.len() / fb * fb;
            for c in carry[..whole].chunks_exact(fb) {
                tb.push(f32::from_le_bytes([c[0], c[1], c[2], c[3]]));
                if chans == 2 {
                    tb_pre.push(f32::from_le_bytes([c[4], c[5], c[6], c[7]]));
                }
                samples += 1;
            }
            carry.drain(..whole);
            if progress > 0 && samples / rate as u64 >= next_report {
                let r = audio::analyse_tone(&tb.blocks, skip_s * 100);
                println!(
                    "  t={}s blocks={} dropouts={} jumps={}",
                    samples / rate as u64,
                    r.steady,
                    r.dropouts.len(),
                    r.jumps.len()
                );
                next_report += progress;
            }
        }
        stop.store(true, Ordering::Relaxed);
        let _ = rec.kill();
        let _ = play.kill();
        let _ = rec.wait();
        let _ = play.wait();
        let _ = writer.join();
        if samples < total {
            return Err(format!(
                "recording ended early: {samples} of {total} samples after {:.1}s",
                t0.elapsed().as_secs_f32()
            ));
        }

        let r = audio::analyse_tone(&tb.blocks, skip_s * 100);
        println!(
            "{} blocks of 10 ms, nominal level {:.1} dBFS (tone {:.1} dBFS rms), tap {tap}",
            r.steady,
            20.0 * (r.nominal.max(1e-9) as f64).log10(),
            20.0 * (level / 2f64.sqrt()).log10()
        );
        for (label, hits) in [("level dropouts", &r.dropouts), ("phase jumps", &r.jumps)] {
            let at: Vec<String> = hits
                .iter()
                .take(15)
                .map(|i| format!("{:.2}s", skip_s as f32 + *i as f32 / 100.0))
                .collect();
            println!("{label}: {} {}", hits.len(), at.join(" "));
        }
        println!(
            "SOAK blocks={} dropouts={} jumps={} nominal_db={:.1}",
            r.steady,
            r.dropouts.len(),
            r.jumps.len(),
            20.0 * (r.nominal.max(1e-9) as f64).log10()
        );
        if pre_tap.is_some() {
            let q = audio::analyse_tone(&tb_pre.blocks, skip_s * 100);
            let at = |v: &[usize]| {
                v.iter()
                    .take(15)
                    .map(|i| format!("{:.2}s", skip_s as f32 + *i as f32 / 100.0))
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            println!(
                "PRE (before the engine) level dropouts: {} {}",
                q.dropouts.len(),
                at(&q.dropouts)
            );
            println!(
                "PRE (before the engine) phase jumps: {} {}",
                q.jumps.len(),
                at(&q.jumps)
            );
            println!("PRE dropouts={} jumps={}", q.dropouts.len(), q.jumps.len());
            // a glitch counts as "before the engine" when the pre tap has one within 30 ms of it
            let near = |a: &[usize], b: &[usize]| {
                a.iter()
                    .filter(|x| b.iter().any(|y| x.abs_diff(*y) <= 3))
                    .count()
            };
            let (post_hits, pre_hits): (Vec<usize>, Vec<usize>) = (
                r.dropouts.iter().chain(r.jumps.iter()).copied().collect(),
                q.dropouts.iter().chain(q.jumps.iter()).copied().collect(),
            );
            let before = near(&post_hits, &pre_hits);
            println!(
                "SOAK_CLASS post_glitches={} before_engine={} engine_only={}",
                post_hits.len(),
                before,
                post_hits.len() - before
            );
        }
        if r.nominal < 0.001 {
            println!(
                "FAIL no tone reached the tap (nominal level {:.5})",
                r.nominal
            );
            std::process::exit(1);
        }
        if r.dropouts.len() > max_drop || r.jumps.len() > max_jump {
            println!(
                "FAIL dropouts {} > {max_drop} or jumps {} > {max_jump}",
                r.dropouts.len(),
                r.jumps.len()
            );
            std::process::exit(1);
        }
        println!(
            "ok   dropouts {} <= {max_drop}, jumps {} <= {max_jump}",
            r.dropouts.len(),
            r.jumps.len()
        );
        Ok(())
    }
}
