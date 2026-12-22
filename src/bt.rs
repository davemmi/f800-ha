//! Bluetooth through bluetoothctl, audio through bluez-alsa (A2DP sink: a
//! phone plays on the F800 speaker or line out), as f800-ui does it.

use std::process::Command;

fn out(args: &[&str]) -> String {
    Command::new("bluetoothctl")
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

fn sh(cmd: &str) {
    let _ = Command::new("sh").arg("-c").arg(cmd).status();
}

pub fn powered() -> bool {
    out(&["show"]).lines().any(|l| l.trim() == "Powered: yes")
}

pub fn set_power(on: bool) {
    if on {
        let _ = Command::new("bluetoothctl").args(["power", "on"]).status();
        // audio from a connected phone to the speaker
        sh("pidof bluealsa >/dev/null || bluealsa -p a2dp-sink >/tmp/bluealsa.log 2>&1 &");
        sh("pidof bluealsa-aplay >/dev/null || bluealsa-aplay >/tmp/bluealsa-aplay.log 2>&1 &");
    } else {
        let _ = Command::new("bluetoothctl").args(["power", "off"]).status();
        sh("killall bluealsa-aplay bluealsa 2>/dev/null");
    }
}

/// "Device AA:BB:.. Name" lines -> (mac, name)
fn devices(filter: &str) -> Vec<(String, String)> {
    let mut text = out(&["devices", filter]);
    if !text.contains("Device ") && filter == "Paired" {
        text = out(&["paired-devices"]); // older bluetoothctl
    }
    text.lines()
        .filter_map(|l| {
            let rest = l.trim().strip_prefix("Device ")?;
            let (mac, name) = rest.split_once(' ').unwrap_or((rest, rest));
            Some((mac.to_string(), name.trim().to_string()))
        })
        .collect()
}

pub fn paired() -> Vec<(String, String)> {
    devices("Paired")
}

/// name of the connected device, if any
pub fn connected() -> Option<String> {
    let list = devices("Connected");
    if let Some((_, n)) = list.first() {
        return Some(n.clone());
    }
    // older bluetoothctl without the filter: ask each paired device
    paired()
        .into_iter()
        .find(|(mac, _)| out(&["info", mac]).lines().any(|l| l.trim() == "Connected: yes"))
        .map(|(_, n)| n)
}

pub fn connect(name: &str) {
    let Some((mac, _)) = paired().into_iter().find(|(_, n)| n == name) else { return };
    if !powered() {
        set_power(true);
    }
    let _ = Command::new("bluetoothctl").args(["trust", &mac]).status();
    let _ = Command::new("timeout").args(["20", "bluetoothctl", "connect", &mac]).status();
}

pub fn disconnect() {
    for (mac, _) in devices("Connected") {
        let _ = Command::new("bluetoothctl").args(["disconnect", &mac]).status();
    }
}
