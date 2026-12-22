//! Status icons: Wi-Fi signal, Bluetooth power, microphone (ADC1 capture
//! volume of the internal codec; 0 = muted). Polled every few seconds.

use std::process::Command;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

pub struct Status {
    /// 0 = not connected, 1 = weak (below -75 dBm), 2 = good
    pub wifi: i32,
    pub bt: bool,
    /// None: no microphone control found
    pub mic: Option<bool>,
}

pub enum Cmd {
    ToggleBt,
    ToggleMic,
}

const MIC_CARD: &str = "audiocodec";
const MIC_CTL: &str = "name=ADC1 Capture Volume";
const MIC_SAVE: &str = "/data/f800-ha.mic";

fn out(cmd: &str, args: &[&str]) -> String {
    Command::new(cmd)
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

fn wifi() -> i32 {
    let link = out("iw", &["dev", "wlan0", "link"]);
    if !link.starts_with("Connected") {
        return 0;
    }
    let dbm = link
        .lines()
        .find_map(|l| l.trim().strip_prefix("signal:"))
        .and_then(|v| v.split_whitespace().next()?.parse::<i32>().ok())
        .unwrap_or(-50);
    if dbm < -75 { 1 } else { 2 }
}

/// (current, max) of the capture volume
fn mic_volume() -> Option<(u32, u32)> {
    let o = out("amixer", &["-c", MIC_CARD, "cget", MIC_CTL]);
    let max = o.split(',').find_map(|p| p.trim().strip_prefix("max=")).and_then(|v| v.parse().ok())?;
    let cur = o.lines().find_map(|l| l.trim().strip_prefix(": values=")).and_then(|v| v.split(',').next()?.parse().ok())?;
    Some((cur, max))
}

fn toggle_mic() {
    let Some((cur, max)) = mic_volume() else { return };
    let new = if cur > 0 {
        let _ = std::fs::write(MIC_SAVE, cur.to_string());
        0
    } else {
        std::fs::read_to_string(MIC_SAVE)
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .filter(|&v: &u32| v > 0)
            .unwrap_or(max * 5 / 8)
    };
    let _ = Command::new("amixer").args(["-q", "-c", MIC_CARD, "cset", MIC_CTL, &new.to_string()]).status();
}

pub fn run<T>(tx: Sender<T>, wrap: fn(Status) -> T, cmds: Receiver<Cmd>) {
    loop {
        let st = Status { wifi: wifi(), bt: crate::bt::powered(), mic: mic_volume().map(|(c, _)| c > 0) };
        if tx.send(wrap(st)).is_err() {
            return;
        }
        match cmds.recv_timeout(Duration::from_secs(5)) {
            Ok(Cmd::ToggleBt) => crate::bt::set_power(!crate::bt::powered()),
            Ok(Cmd::ToggleMic) => toggle_mic(),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}
