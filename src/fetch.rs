//! System information in the style of fastfetch: a logo on the left,
//! "key: value" lines on the right, with live values from /proc and /sys.

use std::process::Command;
use std::sync::Mutex;

pub struct Line {
    pub key: String,
    pub value: String,
    /// 0..1 for a usage bar, negative for none
    pub bar: f32,
}

/// previous /proc/stat sample (busy, total) for the CPU load
static CPU_PREV: Mutex<Option<(u64, u64)>> = Mutex::new(None);

pub const LOGO: &str = concat!(
    "         ▄▄▄▄\n",
    "      ▄████████▄\n",
    "    ▄████▀▀▀▀████▄\n",
    "  ▄████▀  ▄▄  ▀████▄\n",
    "▄████▀   ████   ▀████▄\n",
    "███▀      ██      ▀███\n",
    "███   ▄▄  ██  ▄▄   ███\n",
    "███   ▀██▄██▄██▀   ███\n",
    "███      ▀██▀      ███\n",
    "███       ██       ███\n",
    "███▄▄▄▄▄▄▄██▄▄▄▄▄▄▄███\n",
    "▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀\n",
    "\n",
    "   F800 · Home Panel",
);

fn read(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_default().trim().to_string()
}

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

fn mib(bytes: u64) -> String {
    if bytes >= 10 << 30 {
        format!("{:.0} GiB", bytes as f64 / (1u64 << 30) as f64)
    } else if bytes >= 1 << 30 {
        format!("{:.1} GiB", bytes as f64 / (1u64 << 30) as f64).replace('.', ",")
    } else {
        format!("{} MiB", bytes >> 20)
    }
}

/// (used, total) bytes of a mounted file system
fn disk(path: &str) -> Option<(u64, u64)> {
    let c = std::ffi::CString::new(path).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    let total = s.f_blocks as u64 * s.f_frsize as u64;
    let free = s.f_bfree as u64 * s.f_frsize as u64;
    (total > 0).then_some((total - free, total))
}

fn usage(used: u64, total: u64) -> (String, f32) {
    let p = used as f32 / total.max(1) as f32;
    (format!("{} / {} ({:.0} %)", mib(used), mib(total), p * 100.0), p)
}

/// CPU busy share since the last call
fn cpu_load() -> Option<f32> {
    let stat = read("/proc/stat");
    let nums: Vec<u64> = stat.lines().next()?.split_whitespace().skip(1).filter_map(|v| v.parse().ok()).collect();
    if nums.len() < 4 {
        return None;
    }
    let total: u64 = nums.iter().sum();
    let idle = nums[3] + nums.get(4).copied().unwrap_or(0);
    let busy = total - idle;
    let mut prev = CPU_PREV.lock().unwrap();
    let r = prev.and_then(|(b, t)| (total > t).then(|| (busy - b.min(busy)) as f32 / (total - t) as f32));
    *prev = Some((busy, total));
    r
}

fn uptime() -> String {
    let s = read("/proc/uptime").split_whitespace().next().and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0) as u64;
    let (d, h, m) = (s / 86_400, s % 86_400 / 3_600, s % 3_600 / 60);
    match (d, h) {
        (0, 0) => format!("{m} Min"),
        (0, _) => format!("{h} Std, {m} Min"),
        _ => format!("{d} {}, {h} Std, {m} Min", if d == 1 { "Tag" } else { "Tage" }),
    }
}

fn os() -> String {
    let rel = read("/etc/os-release");
    let name = field(&rel, "PRETTY_NAME=").map(|v| v.trim_matches('"').to_string()).unwrap_or_else(|| "Linux".into());
    let arch = run("uname", &["-m"]);
    format!("{name} {}", arch.trim()).trim().to_string()
}

fn cpu() -> String {
    let info = read("/proc/cpuinfo");
    let cores = info.lines().filter(|l| l.starts_with("processor")).count().max(1);
    let model = field(&info, "model name\t:")
        .or_else(|| field(&info, "Processor\t:"))
        .unwrap_or("ARMv7")
        .split(" rev ")
        .next()
        .unwrap_or("ARMv7")
        .to_string();
    let mhz = read("/sys/devices/system/cpu/cpu0/cpufreq/cpuinfo_max_freq").parse::<u64>().ok().map(|k| k / 1000);
    let at = mhz.map(|m| format!(" @ {m} MHz")).unwrap_or_default();
    if read("/proc/device-tree/compatible").contains("sun8i-v8") || model.starts_with("ARMv7") {
        format!("Allwinner V853 · Cortex-A7 ({cores}){at}")
    } else {
        format!("{model} ({cores}){at}")
    }
}

fn temperature() -> Option<String> {
    let t = read("/sys/class/thermal/thermal_zone0/temp").parse::<f32>().ok()?;
    Some(format!("{:.1} °C", t / 1000.0).replace('.', ","))
}

fn wifi() -> (String, String) {
    let link = run("iw", &["dev", "wlan0", "link"]);
    let wifi = if link.starts_with("Connected") {
        let freq = field(&link, "freq:").and_then(|f| f.parse::<f32>().ok()).unwrap_or(0.0);
        format!(
            "{} · {} · {}",
            field(&link, "SSID:").unwrap_or("?"),
            field(&link, "signal:").unwrap_or("?"),
            if freq > 4000.0 { "5 GHz" } else { "2,4 GHz" }
        )
    } else {
        "nicht verbunden".into()
    };
    let addr = run("ip", &["-4", "-o", "addr", "show", "wlan0"]);
    let ip = addr.split_whitespace().skip_while(|w| *w != "inet").nth(1).unwrap_or("keine").to_string();
    (wifi, ip)
}

/// the mount point of the exFAT media partition, if mounted
fn media_mount() -> Option<String> {
    read("/proc/mounts").lines().find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        (f.len() > 2 && (f[2] == "exfat" || f[2] == "vfat") && f[1] != "/boot").then(|| f[1].to_string())
    })
}

pub fn title() -> String {
    let host = read("/proc/sys/kernel/hostname");
    format!("root@{}", if host.is_empty() { "f800" } else { &host })
}

pub fn lines(ha_status: &str, bt_on: bool, display_pct: i32, screen_on: bool) -> Vec<Line> {
    let mut v = Vec::new();
    let mut add = |k: &str, val: String, bar: f32| v.push(Line { key: k.into(), value: val, bar });
    add("OS", os(), -1.0);
    let model = read("/proc/device-tree/model").trim_end_matches('\0').to_string();
    add("Host", if model.is_empty() { "BAUHN Smart Display AIBCP-1225 (F800)".into() } else { model }, -1.0);
    add("Kernel", format!("Linux {}", read("/proc/sys/kernel/osrelease")), -1.0);
    add("Laufzeit", uptime(), -1.0);
    add("Panel", format!("f800-ha {} (Rust, Slint)", env!("CARGO_PKG_VERSION")), -1.0);
    add(
        "Display",
        format!("1024x600 · {}", if screen_on { format!("Helligkeit {display_pct} %") } else { "aus".into() }),
        -1.0,
    );
    add("CPU", cpu(), -1.0);
    let load = read("/proc/loadavg");
    let load: Vec<&str> = load.split_whitespace().take(3).collect();
    if CPU_PREV.lock().unwrap().is_none() {
        // first look: take a short sample so the load is there right away
        cpu_load();
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    match cpu_load() {
        Some(p) => add("CPU-Last", format!("{:.0} % · Load {}", p * 100.0, load.join(" ")), p),
        None => add("CPU-Last", format!("Load {}", load.join(" ")), -1.0),
    }
    if let Some(t) = temperature() {
        add("Temperatur", t, -1.0);
    }
    let mem = read("/proc/meminfo");
    let kb = |k: &str| field(&mem, k).and_then(|x| x.split_whitespace().next()?.parse::<u64>().ok()).unwrap_or(0) * 1024;
    let (total, avail) = (kb("MemTotal:"), kb("MemAvailable:"));
    let (s, p) = usage(total - avail.min(total), total);
    add("Speicher", s, p);
    if let Some((u, t)) = disk("/") {
        let (s, p) = usage(u, t);
        add("System (/)", format!("{s} · ro"), p);
    }
    if let Some((u, t)) = disk("/data") {
        let (s, p) = usage(u, t);
        add("Daten (/data)", s, p);
    }
    if let Some(m) = media_mount() {
        if let Some((u, t)) = disk(&m) {
            let (s, p) = usage(u, t);
            add(&format!("Medien ({m})"), s, p);
        }
    }
    let (w, ip) = wifi();
    add("WLAN", w, -1.0);
    add("IP (wlan0)", ip, -1.0);
    add("Home Assistant", ha_status.to_string(), -1.0);
    let mqtt = crate::mqtt::STATUS.lock().unwrap().clone();
    add("MQTT", if mqtt.is_empty() { "aus".into() } else { mqtt }, -1.0);
    add("Bluetooth", if bt_on { "an" } else { "aus" }.into(), -1.0);
    let now = crate::clock::unix_now();
    add(
        "Uhrzeit",
        if crate::clock::is_set(now) {
            format!("{} · NTP synchronisiert", crate::clock::time_string(&crate::clock::local(now)))
        } else {
            "noch nicht gestellt (NTP)".into()
        },
        -1.0,
    );
    v
}
