//! Longest silent gap while the output is switched back and forth (WP30: "100 output switches with no gap over 1 s").
//! Plays the soak tone into a sink and records two taps (the two outputs) in ONE stream; per 10 ms block the louder of
//! the two is "the audible output". A gap is a run of blocks where neither tap carries the tone.
//!   cargo run --release --example gap -- --play-to fsx.media --tap test.speakers --tap2 test.headphones --seconds 60
//!   --max-gap-ms N   exit 1 above this (default 1000)     --latency S  default 1024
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
    use crate::support::pw;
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

    pub fn main() {
        if let Err(e) = run() {
            eprintln!("gap: {e}");
            std::process::exit(2);
        }
    }

    fn run() -> Result<(), String> {
        pw::guard_live()?;
        let play_to = arg("--play-to")
            .ok_or("usage: gap --play-to NODE --tap NODE --tap2 NODE [--seconds N]")?;
        let (t1, t2) = (arg("--tap").ok_or("--tap")?, arg("--tap2").ok_or("--tap2")?);
        let seconds: u64 = arg("--seconds")
            .map_or(Ok(30), |s| s.parse())
            .map_err(|_| "--seconds")?;
        let max_gap: f64 = arg("--max-gap-ms")
            .map_or(Ok(1000.0), |s| s.parse())
            .map_err(|_| "--max-gap-ms")?;
        let lat = arg("--latency").unwrap_or_else(|| "1024".into());
        let (p1, p2) = (
            pw::tap_port(&t1).ok_or(format!("no tap on {t1}"))?,
            pw::tap_port(&t2).ok_or(format!("no tap on {t2}"))?,
        );
        let rate = 48000usize;

        let mut rec = pw::spawn(
            "pw-record",
            &[
                "--raw".into(),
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
                "{ node.name=fsm.gap node.autoconnect=false }".into(),
                "-".into(),
            ],
            Stdio::null(),
            Stdio::piped(),
        )?;
        if !pw::wait_port("fsm.gap:input_FL", "-i", 10) {
            let _ = rec.kill();
            return Err("recorder ports did not appear".into());
        }
        pw::link(&p1, "fsm.gap:input_FL")?;
        pw::link(&p2, "fsm.gap:input_FR")?;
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
                play_to,
                "-".into(),
            ],
            Stdio::piped(),
            Stdio::null(),
        )?;
        let stop = Arc::new(AtomicBool::new(false));
        let (mut stdin, st) = (play.stdin.take().unwrap(), stop.clone());
        let writer = std::thread::spawn(move || {
            let w = std::f64::consts::TAU * 1130.0 / rate as f64;
            let (mut n, mut buf) = (0u64, vec![0u8; 4096 * 4]);
            while !st.load(Ordering::Relaxed) {
                for c in buf.chunks_exact_mut(4) {
                    c.copy_from_slice(
                        &((0.05 * (w * (n % 480_000_000) as f64).sin()) as f32).to_le_bytes(),
                    );
                    n += 1;
                }
                if stdin.write_all(&buf).is_err() {
                    break;
                }
            }
        });
        let mut out = rec.stdout.take().unwrap();
        let (mut buf, mut carry, mut frames) = (vec![0u8; 16384], Vec::<u8>::new(), 0usize);
        let (mut acc, mut n) = ([0f64; 2], 0usize);
        let mut blocks: Vec<[f32; 2]> = vec![];
        while frames < seconds as usize * rate {
            let k = out.read(&mut buf).map_err(|e| e.to_string())?;
            if k == 0 {
                break;
            }
            carry.extend_from_slice(&buf[..k]);
            let whole = carry.len() / 8 * 8;
            for f in carry[..whole].chunks_exact(8) {
                for c in 0..2 {
                    let v = f32::from_le_bytes([f[c * 4], f[c * 4 + 1], f[c * 4 + 2], f[c * 4 + 3]])
                        as f64;
                    acc[c] += v * v;
                }
                n += 1;
                frames += 1;
                if n == rate / 100 {
                    blocks.push([
                        (acc[0] / n as f64).sqrt() as f32,
                        (acc[1] / n as f64).sqrt() as f32,
                    ]);
                    acc = [0.0; 2];
                    n = 0;
                }
            }
            carry.drain(..whole);
        }
        stop.store(true, Ordering::Relaxed);
        let _ = rec.kill();
        let _ = play.kill();
        let _ = rec.wait();
        let _ = play.wait();
        let _ = writer.join();

        let steady = &blocks[blocks.len().min(200)..];
        let mut loud: Vec<f32> = steady.iter().map(|b| b[0].max(b[1])).collect();
        loud.sort_by(f32::total_cmp);
        let nominal = loud.get(loud.len() / 2).copied().unwrap_or(0.0);
        if nominal < 0.005 {
            println!("FAIL no tone reached either tap (median level {nominal:.5})");
            std::process::exit(1);
        }
        let (mut gaps, mut run, mut longest, mut moves, mut last) =
            (vec![], 0usize, 0usize, 0usize, 2usize);
        for b in steady {
            if b[0].max(b[1]) < nominal * 0.2 {
                run += 1;
            } else {
                if run > 0 {
                    gaps.push(run);
                    longest = longest.max(run);
                    run = 0;
                }
                let side = if b[0] >= b[1] { 0 } else { 1 };
                if last != 2 && side != last {
                    moves += 1;
                }
                last = side;
            }
        }
        if run > 0 {
            gaps.push(run);
            longest = longest.max(run);
        }
        let longest_ms = longest as f64 * 10.0;
        let long: Vec<String> = gaps
            .iter()
            .filter(|g| **g >= 5)
            .map(|g| format!("{}ms", g * 10))
            .collect();
        println!(
            "{} blocks, tone {:.1} dBFS rms; audible output changed side {moves} times",
            steady.len(),
            20.0 * (nominal as f64).log10()
        );
        println!(
            "silent gaps: {} (>= 50 ms: {}), longest {longest_ms:.0} ms {}",
            gaps.len(),
            long.len(),
            long.join(" ")
        );
        println!(
            "GAP switches_seen={moves} gaps={} longest_ms={longest_ms:.0}",
            gaps.len()
        );
        if longest_ms > max_gap {
            println!("FAIL longest gap {longest_ms:.0} ms > {max_gap} ms");
            std::process::exit(1);
        }
        println!("ok   longest gap {longest_ms:.0} ms <= {max_gap} ms");
        Ok(())
    }
}
