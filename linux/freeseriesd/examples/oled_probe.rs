//! Linux port of `examples/oled_probe.rs`: draws a test pattern on the Arctis Nova Pro base
//! station's OLED (128x64, 1 bit) through HIDIOCSFEATURE, holds it, then gives the display back.
//! Plan §10/§21.9: this is the check that the OLED works through the hidraw feature ioctl.
//! cargo run --example oled_probe -- [seconds]
#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    linux::main()
}

/// Compiles to nothing on other systems (plan §5.1).
#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
mod linux {
    use freeseries::headset::frames;
    use freeseries::headsets::ALL;
    use freeseriesd::hid::{self, DevNode, Node};
    use std::os::fd::{AsFd, AsRawFd};
    use std::path::Path;
    use std::time::Duration;

    pub fn main() -> Result<(), Box<dyn std::error::Error>> {
        let seconds: u64 = std::env::args()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(4);
        let found = hid::scan(Path::new("/sys"));
        let (model, at) =
            hid::pick(&found, &ALL).ok_or("no Nova Pro Wireless base station found")?;
        let path = Path::new("/dev").join(&at.name);
        let holders = hid::holders(Path::new("/proc"), &path);
        if !holders.is_empty() {
            return Err(format!(
                "{} is open in pid {holders:?} (Arctis Sound Manager?): not drawing",
                path.display()
            )
            .into());
        }
        let fd = DevNode.open(&path, (at.vendor, at.product))?;
        let oled = model.oled.as_ref().ok_or("no display")?;
        let (w, h) = (oled.width, oled.height);
        // A frame, a cross through it and a filled block: enough to see orientation and bit order.
        let pixels: Vec<bool> = (0..w * h)
            .map(|i| (i % w, i / w))
            .map(|(x, y)| {
                x == 0
                    || y == 0
                    || x == w - 1
                    || y == h - 1
                    || x == y * 2
                    || x == (h - 1 - y) * 2
                    || (x < 24 && y < 12)
            })
            .collect();
        for report in frames(oled, &pixels) {
            DevNode.set_feature(fd.as_fd(), &report)?;
        }
        println!(
            "pattern sent through HIDIOCSFEATURE({}): a border, a cross, a filled block top left. Holding {seconds} s.",
            oled.report_length
        );
        std::thread::sleep(Duration::from_secs(seconds));
        let mut back = vec![0u8; model.report_length];
        back[..oled.release.len()].copy_from_slice(oled.release);
        if unsafe { libc::write(fd.as_raw_fd(), back.as_ptr().cast(), back.len()) }
            != back.len() as isize
        {
            return Err(std::io::Error::last_os_error().into());
        }
        println!("display handed back");
        Ok(())
    }
}
