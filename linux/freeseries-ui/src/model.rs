//! Device helpers shared by the pages (the Rust side of app/src/devices.ts). The channel list, `shortName` of the
//! sidebar and the first-page rule are the daemon's (`ui_shell`); `short_name` stays for pages that name a device
//! they already hold (the daemon's `ui_shell.names` carries the same for every listed device).
use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub channels: u32,
    pub sample_rate: u32,
    pub spatial: bool,
    /// main | media | chat | mic | micFeed, for our own devices; None for everything else.
    pub role: Option<String>,
}

pub fn parse_devices(v: &Value) -> Vec<Device> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|d| {
                    Some(Device {
                        id: d.get("id")?.as_str()?.to_string(),
                        name: d.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                        channels: d.get("channels").and_then(Value::as_u64).unwrap_or(2) as u32,
                        sample_rate: d.get("sampleRate").and_then(Value::as_u64).unwrap_or(48000) as u32,
                        spatial: d.get("spatial").and_then(Value::as_bool).unwrap_or(false),
                        role: d.get("role").and_then(Value::as_str).map(str::to_string),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// "Headphones (8- Arctis Nova Pro Wireless)" -> "Arctis Nova Pro Wireless" (devices.ts shortName).
pub fn short_name(name: &str) -> String {
    if let (Some(i), true) = (name.find('('), name.ends_with(')')) {
        let inner = &name[i + 1..name.len() - 1];
        let digits = inner.chars().take_while(char::is_ascii_digit).count();
        let inner = if digits > 0 && inner[digits..].starts_with("- ") { &inner[digits + 2..] } else { inner };
        if !inner.is_empty() {
            return inner.to_string();
        }
    }
    name.to_string()
}

pub fn is_role(d: &Device, roles: &[&str]) -> bool {
    d.role.as_deref().is_some_and(|r| roles.contains(&r))
}
pub fn find_virtual(devices: &[Device]) -> Option<&Device> {
    devices.iter().find(|d| is_role(d, &["main"]))
}
/// The end the cleaned-up mic goes into (the Mic page's "cable").
pub fn find_cable_input(devices: &[Device]) -> Option<&Device> {
    devices.iter().find(|d| is_role(d, &["micFeed"]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_name_takes_the_bracketed_part() {
        assert_eq!(short_name("Headphones (8- Arctis Nova Pro Wireless)"), "Arctis Nova Pro Wireless");
        assert_eq!(short_name("Speakers (Realtek)"), "Realtek");
        assert_eq!(short_name("Plain"), "Plain");
    }
}
