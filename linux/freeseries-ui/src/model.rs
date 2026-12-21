//! Device and channel helpers shared by the shell and the pages: the Rust side of app/src/devices.ts and
//! policy.ts `channelsOf` (Linux only, so everything is decided by the daemon's `role`).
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

#[derive(Clone, Debug, PartialEq)]
pub struct Channel {
    /// Stable key settings are stored under: main, media, chat.
    pub key: String,
    pub label: String,
    pub device: Device,
}

/// Kept only for the Mixer page (src/pages/mixer.rs). The shell no longer uses it: the daemon decides the channel list
/// (`ui_shell.channels`, rpc/ui_shell.rs); the Mixer should read it from there and this copy should go.
/// One channel per FreeSeries virtual device, the main one first; a manually picked `source` is one channel too.
pub fn channels_of(devices: &[Device], source: Option<&str>) -> Vec<Channel> {
    if let Some(main) = find_virtual(devices) {
        let extras: Vec<Channel> = devices
            .iter()
            .filter(|d| d.id != main.id && is_role(d, &["main", "media", "chat"]))
            .map(|d| {
                let key = d.role.clone().unwrap_or_else(|| d.id.clone());
                let label = match d.role.as_deref() {
                    Some("media") => "Media".to_string(),
                    Some("chat") => "Chat".to_string(),
                    _ => short_name(&d.name),
                };
                Channel { key, label, device: d.clone() }
            })
            .collect();
        let mut v = vec![Channel { key: "main".into(), label: if extras.is_empty() { "Everything" } else { "Game" }.into(), device: main.clone() }];
        v.extend(extras);
        return v;
    }
    match source {
        Some(id) if !id.is_empty() => {
            let device = devices.iter().find(|d| d.id == id).cloned().unwrap_or(Device { id: id.into(), name: String::new(), channels: 2, sample_rate: 48000, spatial: false, role: None });
            vec![Channel { key: "main".into(), label: "Everything".into(), device }]
        }
        _ => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn short_name_takes_the_bracketed_part() {
        assert_eq!(short_name("Headphones (8- Arctis Nova Pro Wireless)"), "Arctis Nova Pro Wireless");
        assert_eq!(short_name("Speakers (Realtek)"), "Realtek");
        assert_eq!(short_name("Plain"), "Plain");
    }

    #[test]
    fn channels_follow_the_roles() {
        let d = parse_devices(&json!([
            {"id": "a", "name": "FreeSeries", "channels": 2, "sampleRate": 48000, "role": "main"},
            {"id": "b", "name": "FreeSeries Media", "channels": 2, "sampleRate": 48000, "role": "media"},
            {"id": "c", "name": "Speakers", "channels": 2, "sampleRate": 48000}
        ]));
        let c = channels_of(&d, None);
        assert_eq!(c.iter().map(|c| (c.key.as_str(), c.label.as_str())).collect::<Vec<_>>(), vec![("main", "Game"), ("media", "Media")]);
        assert!(channels_of(&d[2..], None).is_empty());
        assert_eq!(channels_of(&d[2..], Some("c"))[0].label, "Everything");
    }
}
