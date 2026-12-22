//! Text of the info page: network, uptime, memory.

use std::process::Command;

fn run(cmd: &str, args: &[&str]) -> String {
    Command::new(cmd)
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|l| l.trim().strip_prefix(key)).map(|v| v.trim())
}

pub fn text(ha_status: &str) -> String {
    let addr = run("ip", &["-4", "-o", "addr", "show", "wlan0"]);
    let ip = addr
        .split_whitespace()
        .skip_while(|w| *w != "inet")
        .nth(1)
        .unwrap_or("keine")
        .to_string();
    let link = run("iw", &["dev", "wlan0", "link"]);
    let wifi = if link.starts_with("Connected") {
        format!(
            "{} · {} · {} MHz",
            field(&link, "SSID:").unwrap_or("?"),
            field(&link, "signal:").unwrap_or("?"),
            field(&link, "freq:").unwrap_or("?"),
        )
    } else {
        "nicht verbunden".to_string()
    };
    let gw = run("ip", &["route"]);
    let gw = gw.lines().find_map(|l| l.strip_prefix("default via ")).and_then(|r| r.split_whitespace().next());
    let up = std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()))
        .unwrap_or(0.0) as u64;
    let mem = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let kb = |k: &str| field(&mem, k).and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok()).unwrap_or(0);
    let now = crate::clock::unix_now();
    format!(
        "WLAN:  {wifi}\nIP:  {ip}   Gateway: {}\nHome Assistant:  {ha_status}\nMQTT:  {}\nUhrzeit:  {}\nLaufzeit:  {} d {} h {} min\nSpeicher frei:  {} MB von {} MB\nf800-ha {}",
        gw.unwrap_or("keins"),
        {
            let m = crate::mqtt::STATUS.lock().unwrap().clone();
            if m.is_empty() { "aus (mqtt_host fehlt)".to_string() } else { m }
        },
        if crate::clock::is_set(now) { "synchronisiert" } else { "noch nicht gestellt (NTP)" },
        up / 86_400,
        up % 86_400 / 3_600,
        up % 3_600 / 60,
        kb("MemAvailable:") / 1024,
        kb("MemTotal:") / 1024,
        env!("CARGO_PKG_VERSION"),
    )
}
