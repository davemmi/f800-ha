//! Volume, mute and speaker of the sound card through amixer. The control
//! names differ per device: config key
//!   audio=card|volume control|limit %|switches used for mute|speaker switch

use std::process::Command;
use std::sync::OnceLock;

#[derive(Clone, Debug)]
pub struct Setup {
    pub card: String,
    pub volume: String,
    /// raw control level (percent) that counts as 100 %
    pub limit: u32,
    /// empty: mute/unmute on the volume control itself
    pub mute: Vec<String>,
    pub speaker: Option<String>,
}

impl Default for Setup {
    fn default() -> Self {
        Setup {
            card: "lineout".into(),
            volume: "Master".into(),
            limit: 100,
            mute: Vec::new(),
            speaker: Some("Speaker".into()),
        }
    }
}

impl Setup {
    pub fn parse(v: &str) -> Setup {
        let mut p = v.split('|').map(|s| s.trim());
        let d = Setup::default();
        Setup {
            card: p.next().filter(|s| !s.is_empty()).map(String::from).unwrap_or(d.card),
            volume: p.next().filter(|s| !s.is_empty()).map(String::from).unwrap_or(d.volume),
            limit: p.next().and_then(|s| s.parse().ok()).unwrap_or(100).clamp(1, 100),
            mute: p.next().unwrap_or("").split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
            speaker: p.next().filter(|s| !s.is_empty()).map(String::from),
        }
    }
}

static SETUP: OnceLock<Setup> = OnceLock::new();

pub fn init(s: Setup) {
    let _ = SETUP.set(s);
}

fn setup() -> &'static Setup {
    SETUP.get_or_init(Setup::default)
}

/// is the configured sound card there?
pub fn card_present() -> bool {
    std::path::Path::new("/proc/asound").join(&setup().card).exists()
}

fn amixer(args: &[&str]) -> String {
    Command::new("amixer")
        .args(["-c", &setup().card])
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// (raw volume %, switch on) from the output of amixer sget
fn parse_sget(o: &str) -> (Option<u32>, Option<bool>) {
    let (mut vol, mut sw) = (None, None);
    for part in o.split('[').skip(1) {
        let v = part.split(']').next().unwrap_or("");
        if vol.is_none() && v.ends_with('%') {
            vol = v.trim_end_matches('%').parse().ok();
        } else if sw.is_none() && (v == "on" || v == "off") {
            sw = Some(v == "on");
        }
    }
    (vol, sw)
}

fn from_raw(raw: u32, limit: u32) -> u32 {
    ((raw * 100 + limit / 2) / limit).min(100)
}

fn to_raw(pct: u32, limit: u32) -> u32 {
    (pct.min(100) * limit + 50) / 100
}

/// (volume 0..100, not muted)
pub fn get() -> (Option<u32>, Option<bool>) {
    let s = setup();
    let (vol, sw) = parse_sget(&amixer(&["sget", &s.volume]));
    let on = match s.mute.first() {
        Some(m) => parse_sget(&amixer(&["sget", m])).1,
        None => sw,
    };
    (vol.map(|v| from_raw(v, s.limit)), on)
}

pub fn set_volume(pct: u32) {
    let s = setup();
    amixer(&["-q", "sset", &s.volume, &format!("{}%", to_raw(pct, s.limit))]);
}

pub fn set_muted(muted: bool) {
    let s = setup();
    if s.mute.is_empty() {
        amixer(&["-q", "sset", &s.volume, if muted { "mute" } else { "unmute" }]);
    }
    for m in &s.mute {
        amixer(&["-q", "sset", m, if muted { "off" } else { "on" }]);
    }
}

pub fn has_speaker_switch() -> bool {
    setup().speaker.is_some()
}

pub fn speaker() -> Option<bool> {
    parse_sget(&amixer(&["sget", setup().speaker.as_ref()?])).1
}

pub fn set_speaker(on: bool) {
    if let Some(s) = &setup().speaker {
        amixer(&["-q", "sset", s, if on { "on" } else { "off" }]);
    }
}

/// keep the mixer over a reboot
pub fn save() {
    let _ = Command::new("alsactl").args(["-f", "/data/asound.state", "store", &setup().card]).output();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn volume() {
        let s = Setup::parse("soho|Speaker|67|Speaker Left,Speaker Right|");
        assert_eq!((s.card.as_str(), s.limit, s.mute.len(), s.speaker.is_none()), ("soho", 67, 2, true));
        for v in 0..=100 {
            assert!(from_raw(to_raw(v, 67), 67).abs_diff(v) <= 1);
            assert_eq!(from_raw(to_raw(v, 100), 100), v);
        }
        let o = "Simple mixer control 'Speaker',0\n  Front Left: Playback 20 [51%] [0.00dB]\n  Front Right: Playback 20 [51%] [on]\n";
        assert_eq!(parse_sget(o), (Some(51), Some(true)));
    }
}
