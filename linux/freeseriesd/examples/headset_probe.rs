//! Linux port of `examples/headset_probe.rs`: talks to an Arctis Nova Pro Wireless base station
//! over raw hidraw and prints what comes back from EVERY hidraw node it has. First, for each node,
//! the interface number and the report ids and usage pages of its report descriptor: on hardware
//! this settles plan §10's open question (do the `07 45` dial events come on the same node as the
//! `06 b0` replies? They do if interface 4's descriptor lists report ids 6 and 7).
//! Then, unless another program holds the station (Arctis Sound Manager) or `--list` is given:
//! the status question, software ChatMix on, and every report for a while.
//! cargo run --example headset_probe -- [seconds] [--list] [--force]
#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    linux::main()
}

/// Compiles to nothing on other systems (plan §5.1).
#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
mod linux {
    use freeseriesd::hid::{self, DevNode, HIDIOCGRDESC, HIDIOCGRDESCSIZE, Node};
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::path::Path;
    use std::time::{Duration, Instant};

    const IDS: [u16; 3] = [0x12E0, 0x12E5, 0x225D];

    /// (report id, usage page of the top-level collection, input/output/feature bytes) from a report descriptor.
    fn reports(desc: &[u8]) -> Vec<(u8, u16, [u32; 3])> {
        let (mut page, mut top_page, mut id, mut size, mut count, mut depth) =
            (0u16, 0u16, 0u8, 0u32, 0u32, 0);
        let mut out: Vec<(u8, u16, [u32; 3])> = Vec::new();
        let mut i = 0;
        while i < desc.len() {
            let b = desc[i];
            if b == 0xFE {
                i += 3 + desc.get(i + 1).copied().unwrap_or(0) as usize; // long item
                continue;
            }
            let len = [0, 1, 2, 4][(b & 3) as usize];
            let mut v = 0u32;
            for k in 0..len {
                v |= (desc.get(i + 1 + k).copied().unwrap_or(0) as u32) << (8 * k);
            }
            match b & 0xFC {
                0x04 => page = v as u16, // Usage Page
                0x84 => id = v as u8,    // Report ID
                0x74 => size = v,        // Report Size
                0x94 => count = v,       // Report Count
                0xA0 => {
                    if depth == 0 {
                        top_page = page;
                    }
                    depth += 1;
                }
                0xC0 => depth -= 1,
                0x80 | 0x90 | 0xB0 => {
                    let kind = match b & 0xFC {
                        0x80 => 0,
                        0x90 => 1,
                        _ => 2,
                    };
                    let at = match out.iter().position(|r| r.0 == id) {
                        Some(at) => at,
                        None => {
                            out.push((id, top_page, [0; 3]));
                            out.len() - 1
                        }
                    };
                    out[at].2[kind] += size * count;
                }
                _ => {}
            }
            i += 1 + len;
        }
        for r in &mut out {
            r.2 = r.2.map(|bits| {
                if bits == 0 {
                    0
                } else {
                    bits.div_ceil(8) + (r.0 != 0) as u32
                }
            }); // bytes incl. the report id
        }
        out
    }

    fn descriptor(fd: &OwnedFd) -> std::io::Result<Vec<u8>> {
        let mut size: libc::c_int = 0;
        if unsafe { libc::ioctl(fd.as_raw_fd(), HIDIOCGRDESCSIZE as _, &mut size) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut desc = vec![0u8; 4 + 4096];
        desc[..4].copy_from_slice(&(size as u32).to_ne_bytes());
        if unsafe { libc::ioctl(fd.as_raw_fd(), HIDIOCGRDESC as _, desc.as_mut_ptr()) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(desc[4..4 + size as usize].to_vec())
    }

    fn hex(b: &[u8]) -> String {
        b.iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn main() -> Result<(), Box<dyn std::error::Error>> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let seconds: u64 = args.iter().find_map(|a| a.parse().ok()).unwrap_or(15);
        let (list, force) = (
            args.iter().any(|a| a == "--list"),
            args.iter().any(|a| a == "--force"),
        );
        let found = hid::scan(Path::new("/sys"));
        println!("{} hidraw node(s) in /sys:", found.len());
        let mut links: Vec<(String, Option<u8>, OwnedFd)> = Vec::new();
        for f in &found {
            let ours = f.bus == 3 && f.vendor == 0x1038 && IDS.contains(&f.product);
            let path = Path::new("/dev").join(&f.name);
            let holders = hid::holders(Path::new("/proc"), &path);
            print!(
                "  {:<9} bus {:04x} {:04x}:{:04x} interface {:<4} {}",
                f.name,
                f.bus,
                f.vendor,
                f.product,
                f.interface.map_or("-".into(), |i| i.to_string()),
                if ours { "<- base station" } else { "" }
            );
            if !holders.is_empty() {
                print!("  held by pid {holders:?}");
            }
            println!();
            if !ours {
                continue;
            }
            match DevNode.open(&path, (f.vendor, f.product)) {
                Err(e) => println!(
                    "      can't open: {e} (is the udev rule installed? `getfacl {}`)",
                    path.display()
                ),
                Ok(fd) => {
                    match descriptor(&fd) {
                        Ok(d) => {
                            for (id, page, [i, o, feat]) in reports(&d) {
                                println!(
                                    "      report id {id:02x}  usage page {page:04x}  in {i:>4} B  out {o:>4} B  feature {feat:>4} B"
                                );
                            }
                        }
                        Err(e) => println!("      no report descriptor: {e}"),
                    }
                    if !holders.is_empty() && !force {
                        println!(
                            "      another program has it open: not writing (pass --force to anyway)"
                        );
                        continue;
                    }
                    links.push((f.name.clone(), f.interface, fd));
                }
            }
        }
        if list || links.is_empty() {
            if links.is_empty() && !list {
                println!("no base station to talk to");
            }
            return Ok(());
        }
        let command = links
            .iter()
            .position(|(_, i, _)| *i == Some(4))
            .ok_or("no interface 4 among the station's nodes")?;
        let send = |bytes: &[u8]| -> std::io::Result<()> {
            let mut message = [0u8; 64];
            message[..bytes.len()].copy_from_slice(bytes);
            if unsafe { libc::write(links[command].2.as_raw_fd(), message.as_ptr().cast(), 64) }
                != 64
            {
                return Err(std::io::Error::last_os_error());
            }
            std::thread::sleep(Duration::from_millis(50)); // the firmware drops commands that come too fast
            Ok(())
        };
        let listen = |for_: Duration| {
            let began = Instant::now();
            let mut fds: Vec<libc::pollfd> = links
                .iter()
                .map(|(_, _, fd)| libc::pollfd {
                    fd: fd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                })
                .collect();
            let mut report = [0u8; 1024];
            let mut last = Vec::new();
            while began.elapsed() < for_ {
                let left = for_.saturating_sub(began.elapsed()).as_millis() as i32;
                if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, left) } <= 0 {
                    continue;
                }
                for (k, p) in fds.iter_mut().enumerate() {
                    if p.revents & libc::POLLIN == 0 {
                        continue;
                    }
                    let n = unsafe { libc::read(p.fd, report.as_mut_ptr().cast(), report.len()) };
                    if n <= 0 {
                        continue;
                    }
                    let n = n as usize;
                    if report[..2] == [0x06, 0xB0] && last == report[..16] {
                        continue; // the status reply repeats every 2 s (other apps ask too): show changes
                    }
                    if report[..2] == [0x06, 0xB0] {
                        last = report[..16].to_vec();
                    }
                    println!(
                        "  {:>6.2}s  {:<9} if {:?}  {}",
                        began.elapsed().as_secs_f32(),
                        links[k].0,
                        links[k].1,
                        hex(&report[..n.min(16)])
                    );
                }
            }
        };
        println!(
            "status (06 b0): [6] battery 0-8, [7] slot battery, [9] mic muted, [0a] ANC, [0e] pairing, [0f] power"
        );
        send(&[0x06, 0xB0])?;
        listen(Duration::from_millis(400));
        println!(
            "software ChatMix on (06 8d 01, 06 49 01). For {seconds} s: turn the ChatMix dial, turn the volume, press mute."
        );
        send(&[0x06, 0x8D, 0x01])?;
        send(&[0x06, 0x49, 0x01])?;
        listen(Duration::from_secs(seconds));
        println!("done (software ChatMix left on, as the Windows probe does)");
        Ok(())
    }

    #[test]
    fn reads_report_ids_from_a_descriptor() {
        // Two top-level collections, vendor page ff00, report 6 (63 B in and out) and report 7 (63 B in), like col01/col02.
        let d = [
            0x06, 0x00, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0x85, 0x06, 0x75, 0x08, 0x95, 0x3F, 0x09,
            0x01, 0x81, 0x02, 0x09, 0x01, 0x91, 0x02, 0xC0, 0x06, 0xC0, 0xFF, 0x09, 0x01, 0xA1,
            0x01, 0x85, 0x07, 0x95, 0x3F, 0x09, 0x01, 0x81, 0x02, 0xC0,
        ];
        assert_eq!(
            reports(&d),
            [(6, 0xFF00, [64, 64, 0]), (7, 0xFFC0, [64, 0, 0])]
        );
    }
}
