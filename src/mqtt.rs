//! The F800 as a Home Assistant device over MQTT discovery: display (on/off,
//! brightness), volume, mute, speaker, Bluetooth, buttons and diagnostics.
//! A small MQTT 3.1.1 client (QoS 0) on a plain TCP connection.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::process::Command;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// for the info page
pub static STATUS: Mutex<String> = Mutex::new(String::new());

fn set_status(s: &str) {
    *STATUS.lock().unwrap() = s.to_string();
}

#[derive(Clone, Debug)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub prefix: String,
    /// this device: short id for topics and entity ids, name, maker, model
    pub slug: String,
    pub name: String,
    pub manufacturer: String,
    pub model: String,
}

/// display state, written by the UI loop
#[derive(Clone, Copy, PartialEq)]
pub struct Display {
    pub on: bool,
    /// 1..255
    pub level: u32,
}

/// commands for the UI loop (it owns the backlight)
pub enum ToUi {
    Display { on: Option<bool>, level: Option<u32> },
}

// ---- MQTT packets ----------------------------------------------------------

fn varlen(mut n: usize, out: &mut Vec<u8>) {
    loop {
        let mut b = (n % 128) as u8;
        n /= 128;
        if n > 0 {
            b |= 0x80;
        }
        out.push(b);
        if n == 0 {
            break;
        }
    }
}

fn mstr(s: &str, out: &mut Vec<u8>) {
    out.extend_from_slice(&(s.len() as u16).to_be_bytes());
    out.extend_from_slice(s.as_bytes());
}

fn packet(header: u8, body: Vec<u8>) -> Vec<u8> {
    let mut p = vec![header];
    varlen(body.len(), &mut p);
    p.extend(body);
    p
}

fn connect_packet(id: &str, user: &str, pass: &str, will_topic: &str) -> Vec<u8> {
    let mut b = Vec::new();
    mstr("MQTT", &mut b);
    b.push(4); // 3.1.1
    let mut flags = 0x02 | 0x04 | 0x20; // clean session, will, will retain
    if !user.is_empty() {
        flags |= 0x80;
    }
    if !pass.is_empty() {
        flags |= 0x40;
    }
    b.push(flags);
    b.extend_from_slice(&60u16.to_be_bytes()); // keep alive
    mstr(id, &mut b);
    mstr(will_topic, &mut b);
    mstr("offline", &mut b);
    if !user.is_empty() {
        mstr(user, &mut b);
    }
    if !pass.is_empty() {
        mstr(pass, &mut b);
    }
    packet(0x10, b)
}

fn publish_packet(topic: &str, payload: &[u8], retain: bool) -> Vec<u8> {
    let mut b = Vec::new();
    mstr(topic, &mut b);
    b.extend_from_slice(payload);
    packet(0x30 | retain as u8, b)
}

fn subscribe_packet(pid: u16, topics: &[&str]) -> Vec<u8> {
    let mut b = pid.to_be_bytes().to_vec();
    for t in topics {
        mstr(t, &mut b);
        b.push(0);
    }
    packet(0x82, b)
}

/// one complete packet from the front of buf: (type byte, body)
fn take_packet(buf: &mut Vec<u8>) -> Option<(u8, Vec<u8>)> {
    let (mut len, mut mult, mut i) = (0usize, 1usize, 1usize);
    loop {
        let b = *buf.get(i)?;
        len += (b & 0x7f) as usize * mult;
        mult *= 128;
        i += 1;
        if b & 0x80 == 0 {
            break;
        }
        if i > 4 {
            buf.clear();
            return None;
        }
    }
    if buf.len() < i + len {
        return None;
    }
    let header = buf[0];
    let body = buf[i..i + len].to_vec();
    buf.drain(..i + len);
    Some((header, body))
}

// ---- device helpers ----------------------------------------------------------

fn out(cmd: &str, args: &[&str]) -> String {
    Command::new(cmd)
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

fn sh(cmd: &str) {
    let _ = Command::new("sh").arg("-c").arg(cmd).status();
}

pub fn mac_id() -> String {
    std::fs::read_to_string("/sys/class/net/wlan0/address")
        .map(|s| s.trim().replace(':', ""))
        .unwrap_or_else(|_| "f800".into())
}

// ---- the device --------------------------------------------------------------

struct Dev {
    cfg: Config,
    id: String,
    base: String,
    stream: TcpStream,
    published: HashMap<String, String>,
    bt_names: Vec<String>,
}

impl Dev {
    fn send(&mut self, p: Vec<u8>) -> Result<(), String> {
        self.stream.write_all(&p).map_err(|e| e.to_string())
    }

    fn publish(&mut self, topic: &str, payload: &str, retain: bool) -> Result<(), String> {
        self.send(publish_packet(topic, payload.as_bytes(), retain))
    }

    /// publish a state only when it changed
    fn state(&mut self, key: &str, value: String) -> Result<(), String> {
        if self.published.get(key) == Some(&value) {
            return Ok(());
        }
        let topic = format!("{}/{}", self.base, key);
        self.publish(&topic, &value, true)?;
        self.published.insert(key.to_string(), value);
        Ok(())
    }

    fn device(&self) -> Value {
        json!({
            "identifiers": [format!("{}_{}", self.cfg.slug, self.id)],
            "name": self.cfg.name,
            "manufacturer": self.cfg.manufacturer,
            "model": self.cfg.model,
            "sw_version": format!("f800-ha {}", env!("CARGO_PKG_VERSION")),
        })
    }

    fn config(&mut self, component: &str, obj: &str, mut v: Value) -> Result<(), String> {
        let m = v.as_object_mut().unwrap();
        m.insert("unique_id".into(), json!(format!("{}_{}_{}", self.cfg.slug, self.id, obj)));
        // object_id is deprecated since HA 2025.10: suggest the entity id with its domain
        m.insert("default_entity_id".into(), json!(format!("{component}.{}_{obj}", self.cfg.slug)));
        m.insert("device".into(), self.device());
        m.insert("availability_topic".into(), json!(format!("{}/status", self.base)));
        let topic = format!("{}/{}/{}_{}/{}/config", self.cfg.prefix, component, self.cfg.slug, self.id, obj);
        self.publish(&topic, &v.to_string(), true)
    }

    fn discovery(&mut self) -> Result<(), String> {
        let b = self.base.clone();
        self.config("light", "display", json!({
            "name": "Display", "icon": "mdi:monitor",
            "command_topic": format!("{b}/display/set"), "state_topic": format!("{b}/display"),
            "brightness_command_topic": format!("{b}/brightness/set"),
            "brightness_state_topic": format!("{b}/brightness"), "brightness_scale": 255,
            "on_command_type": "brightness",
        }))?;
        if crate::device::has_audio() {
        self.config("number", "volume", json!({
            "name": "Lautstärke", "icon": "mdi:volume-high", "mode": "slider",
            "min": 0, "max": 100, "step": 1, "unit_of_measurement": "%",
            "command_topic": format!("{b}/volume/set"), "state_topic": format!("{b}/volume"),
        }))?;
        self.config("switch", "mute", json!({
            "name": "Ton aus", "icon": "mdi:volume-off",
            "command_topic": format!("{b}/mute/set"), "state_topic": format!("{b}/mute"),
        }))?;
        if crate::audio::has_speaker_switch() {
        self.config("switch", "speaker", json!({
            "name": "Interner Lautsprecher", "icon": "mdi:speaker",
            "command_topic": format!("{b}/speaker/set"), "state_topic": format!("{b}/speaker"),
        }))?;
        }
        }
        if crate::device::has_bluetooth() {
        self.config("switch", "bluetooth", json!({
            "name": "Bluetooth", "icon": "mdi:bluetooth",
            "command_topic": format!("{b}/bluetooth/set"), "state_topic": format!("{b}/bluetooth"),
        }))?;
        self.bt_select()?;
        }
        self.config("button", "reboot", json!({
            "name": "Neustart", "device_class": "restart", "entity_category": "config",
            "command_topic": format!("{b}/reboot/press"),
        }))?;
        self.config("button", "wifi_rejoin", json!({
            "name": "WLAN neu verbinden", "icon": "mdi:wifi-refresh", "entity_category": "config",
            "command_topic": format!("{b}/wifi/press"),
        }))?;
        if crate::status::battery().is_some() {
            self.config("sensor", "battery", json!({
                "name": "Akku", "device_class": "battery", "unit_of_measurement": "%",
                "state_class": "measurement", "entity_category": "diagnostic",
                "state_topic": format!("{b}/battery"),
            }))?;
            self.config("binary_sensor", "charging", json!({
                "name": "Lädt", "device_class": "battery_charging", "entity_category": "diagnostic",
                "state_topic": format!("{b}/charging"),
            }))?;
        }
        self.config("sensor", "wifi_signal", json!({
            "name": "WLAN-Signal", "device_class": "signal_strength", "unit_of_measurement": "dBm",
            "state_class": "measurement", "entity_category": "diagnostic",
            "state_topic": format!("{b}/wifi_signal"),
        }))?;
        self.config("sensor", "ip", json!({
            "name": "IP-Adresse", "icon": "mdi:ip-network", "entity_category": "diagnostic",
            "state_topic": format!("{b}/ip"),
        }))?;
        self.config("sensor", "boot", json!({
            "name": "Gestartet", "device_class": "timestamp", "entity_category": "diagnostic",
            "state_topic": format!("{b}/boot"),
        }))?;
        self.config("sensor", "mem_free", json!({
            "name": "Freier Speicher", "icon": "mdi:memory", "unit_of_measurement": "MB",
            "state_class": "measurement", "entity_category": "diagnostic",
            "state_topic": format!("{b}/mem_free"),
        }))?;
        Ok(())
    }

    /// select with the paired devices; choosing one connects it
    fn bt_select(&mut self) -> Result<(), String> {
        let b = self.base.clone();
        let mut options = vec!["—".to_string()];
        options.extend(self.bt_names.iter().cloned());
        self.config("select", "bt_device", json!({
            "name": "Bluetooth verbinden", "icon": "mdi:bluetooth-connect", "options": options,
            "command_topic": format!("{b}/bt_device/set"), "state_topic": format!("{b}/bt_device"),
        }))
    }

    /// read everything the device reports and publish what changed
    fn poll(&mut self) -> Result<(), String> {
        if crate::device::has_audio() {
        let (vol, unmuted) = crate::audio::get();
        if let Some(v) = vol {
            self.state("volume", v.to_string())?;
        }
        if let Some(on) = unmuted {
            self.state("mute", if on { "OFF" } else { "ON" }.into())?;
        }
        if let Some(sp) = crate::audio::speaker() {
            self.state("speaker", if sp { "ON" } else { "OFF" }.into())?;
        }
        }
        if crate::device::has_bluetooth() {
        let bt_on = crate::bt::powered();
        self.state("bluetooth", if bt_on { "ON" } else { "OFF" }.into())?;
        let names: Vec<String> = crate::bt::paired().into_iter().map(|(_, n)| n).collect();
        if names != self.bt_names {
            self.bt_names = names;
            self.bt_select()?;
        }
        let conn = if bt_on { crate::bt::connected() } else { None };
        self.state("bt_device", conn.unwrap_or_else(|| "—".into()))?;
        }

        if let Some((level, charging)) = crate::status::battery() {
            self.state("battery", level.to_string())?;
            self.state("charging", if charging { "ON" } else { "OFF" }.into())?;
        }
        let link = out("iw", &["dev", "wlan0", "link"]);
        if let Some(dbm) = link
            .lines()
            .find_map(|l| l.trim().strip_prefix("signal:"))
            .and_then(|v| v.split_whitespace().next().map(|s| s.to_string()))
        {
            self.state("wifi_signal", dbm)?;
        }
        let addr = out("ip", &["-4", "-o", "addr", "show", "wlan0"]);
        if let Some(ip) = addr.split_whitespace().skip_while(|w| *w != "inet").nth(1) {
            let ip = ip.split('/').next().unwrap_or(ip).to_string();
            self.state("ip", ip)?;
        }
        let mem = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
        if let Some(kb) = mem
            .lines()
            .find_map(|l| l.strip_prefix("MemAvailable:"))
            .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
        {
            self.state("mem_free", (kb / 1024).to_string())?;
        }
        // boot time once the clock is set
        let now = crate::clock::unix_now();
        if crate::clock::is_set(now) {
            let up = std::fs::read_to_string("/proc/uptime")
                .ok()
                .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
                .unwrap_or(0.0) as i64;
            let t = now - up;
            // to the minute, so it does not change with every poll
            let iso = crate::clock::iso_utc(t - t.rem_euclid(60));
            self.state("boot", iso)?;
        }
        Ok(())
    }

    fn display(&mut self, d: Display) -> Result<(), String> {
        self.state("display", if d.on { "ON" } else { "OFF" }.into())?;
        self.state("brightness", d.level.to_string())
    }

    fn command(&mut self, topic: &str, payload: &str, ui: &dyn Fn(ToUi)) -> Result<(), String> {
        let Some(key) = topic.strip_prefix(&format!("{}/", self.base)) else {
            // Home Assistant restarted: announce everything again
            if topic.ends_with("/status") && payload == "online" {
                self.published.clear();
                self.discovery()?;
                let b = format!("{}/status", self.base);
                self.publish(&b, "online", true)?;
            }
            return Ok(());
        };
        let on = payload.eq_ignore_ascii_case("ON");
        match key {
            "display/set" => ui(ToUi::Display { on: Some(on), level: None }),
            "brightness/set" => {
                if let Ok(v) = payload.trim().parse::<u32>() {
                    ui(ToUi::Display { on: Some(v > 0), level: Some(v.clamp(1, 255)) });
                }
            }
            "volume/set" => {
                if let Ok(v) = payload.trim().parse::<f64>() {
                    crate::audio::set_volume(v.round().clamp(0.0, 100.0) as u32);
                    crate::audio::save();
                }
            }
            "mute/set" => {
                crate::audio::set_muted(on);
                crate::audio::save();
            }
            "speaker/set" => {
                crate::audio::set_speaker(on);
                crate::audio::save();
            }
            "bluetooth/set" => crate::bt::set_power(on),
            "bt_device/set" => {
                let name = payload.to_string();
                // connecting takes seconds: do not block the MQTT loop
                std::thread::spawn(move || {
                    if name == "—" {
                        crate::bt::disconnect();
                    } else {
                        crate::bt::connect(&name);
                    }
                });
            }
            "reboot/press" => {
                let _ = Command::new("reboot").spawn();
            }
            "wifi/press" => {
                std::thread::spawn(|| sh("wifi-client restart"));
            }
            _ => return Ok(()),
        }
        // show the result right away instead of at the next poll
        self.poll()
    }
}

pub fn run<T>(cfg: Config, shared: Arc<Mutex<Display>>, tx: Sender<T>, wrap: fn(ToUi) -> T) {
    let ui = |m: ToUi| {
        let _ = tx.send(wrap(m));
    };
    let mut backoff = 5;
    loop {
        let err = session(&cfg, &shared, &ui);
        eprintln!("f800-ha: MQTT: {err}");
        set_status(&err);
        std::thread::sleep(Duration::from_secs(backoff));
        backoff = (backoff * 2).min(60);
        if err.contains("abgelehnt") {
            backoff = 120;
        }
    }
}

fn session(cfg: &Config, shared: &Arc<Mutex<Display>>, ui: &dyn Fn(ToUi)) -> String {
    let addr = match (cfg.host.as_str(), cfg.port).to_socket_addrs().ok().and_then(|mut a| a.next()) {
        Some(a) => a,
        None => return format!("{} nicht auflösbar", cfg.host),
    };
    let stream = match TcpStream::connect_timeout(&addr, Duration::from_secs(5)) {
        Ok(s) => s,
        Err(e) => return format!("{}: {e}", cfg.host),
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let id = mac_id();
    let base = format!("{}/{id}", cfg.slug);
    let mut dev = Dev {
        cfg: cfg.clone(),
        id: id.clone(),
        base: base.clone(),
        stream,
        published: HashMap::new(),
        bt_names: if crate::device::has_bluetooth() {
            crate::bt::paired().into_iter().map(|(_, n)| n).collect()
        } else {
            Vec::new()
        },
    };
    let r = (|| -> Result<(), String> {
        dev.send(connect_packet(&format!("{}-{id}", cfg.slug), &cfg.user, &cfg.password, &format!("{base}/status")))?;
        let mut buf = Vec::new();
        let mut tmp = [0u8; 2048];
        let started = Instant::now();
        loop {
            if let Some((h, body)) = take_packet(&mut buf) {
                if h >> 4 == 2 {
                    return match body.get(1) {
                        Some(0) => Ok(()),
                        Some(4) | Some(5) => Err("Login abgelehnt (mqtt_user/mqtt_password)".into()),
                        Some(rc) => Err(format!("Verbindung abgelehnt ({rc})")),
                        None => Err("ungültige Antwort".into()),
                    };
                }
            }
            if started.elapsed() > Duration::from_secs(10) {
                return Err("keine Antwort vom Broker".into());
            }
            let n = match dev.stream.read(&mut tmp) {
                Ok(n) => n,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.to_string()),
            };
            if n == 0 {
                return Err("Verbindung geschlossen".into());
            }
            buf.extend_from_slice(&tmp[..n]);
        }
    })();
    if let Err(e) = r {
        return e;
    }
    eprintln!("f800-ha: MQTT connected to {}", cfg.host);
    set_status(&format!("verbunden ({})", cfg.host));

    let r = (|| -> Result<(), String> {
        dev.discovery()?;
        dev.publish(&format!("{base}/status"), "online", true)?;
        let subs = [format!("{base}/+/set"), format!("{base}/+/press"), format!("{}/status", cfg.prefix)];
        dev.send(subscribe_packet(1, &subs.iter().map(|s| s.as_str()).collect::<Vec<_>>()))?;
        dev.poll()?;
        let _ = dev.stream.set_read_timeout(Some(Duration::from_millis(200)));
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let (mut last_poll, mut last_ping) = (Instant::now(), Instant::now());
        let mut last_display: Option<Display> = None;
        loop {
            match dev.stream.read(&mut tmp) {
                Ok(0) => return Err("Verbindung geschlossen".into()),
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
                Err(e) => return Err(e.to_string()),
            }
            while let Some((h, body)) = take_packet(&mut buf) {
                if h >> 4 == 3 {
                    // PUBLISH, QoS 0: topic length, topic, payload
                    if body.len() < 2 {
                        continue;
                    }
                    let tl = u16::from_be_bytes([body[0], body[1]]) as usize;
                    let qos = (h >> 1) & 3;
                    let start = 2 + tl + if qos > 0 { 2 } else { 0 };
                    if body.len() < start {
                        continue;
                    }
                    let topic = String::from_utf8_lossy(&body[2..2 + tl]).into_owned();
                    let payload = String::from_utf8_lossy(&body[start..]).into_owned();
                    dev.command(&topic, &payload, ui)?;
                }
            }
            let d = *shared.lock().unwrap();
            if last_display != Some(d) {
                dev.display(d)?;
                last_display = Some(d);
            }
            if last_poll.elapsed() > Duration::from_secs(15) {
                dev.poll()?;
                last_poll = Instant::now();
            }
            if last_ping.elapsed() > Duration::from_secs(30) {
                dev.send(vec![0xc0, 0x00])?;
                last_ping = Instant::now();
            }
        }
    })();
    r.err().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn packets() {
        let mut v = Vec::new();
        varlen(321, &mut v);
        assert_eq!(v, vec![0xc1, 0x02]);
        let mut buf = publish_packet("a/b", b"ON", false);
        buf.extend_from_slice(&[0xd0, 0x00]);
        let (h, body) = take_packet(&mut buf).unwrap();
        assert_eq!(h, 0x30);
        assert_eq!(&body[2..5], b"a/b");
        assert_eq!(take_packet(&mut buf).unwrap().0, 0xd0);
        assert!(buf.is_empty());
    }
}
