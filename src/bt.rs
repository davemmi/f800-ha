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

const PAIR: &str = "/usr/sbin/bt-pair";

/// is there a script that makes this device visible for a while?
pub fn can_pair() -> bool {
    std::path::Path::new(PAIR).exists()
}

/// visible and pairable for two minutes, in the background
pub fn pair() {
    if !powered() {
        set_power(true);
    }
    let _ = Command::new("setsid").arg(PAIR).spawn();
}

pub fn powered() -> bool {
    out(&["show"]).lines().any(|l| l.trim() == "Powered: yes")
}

pub fn set_power(on: bool) {
    if on {
        let _ = Command::new("bluetoothctl").args(["power", "on"]).status();
        // audio from a connected phone to the speaker
        // (the daemon is called bluealsad since bluez-alsa 4.2)
        sh("command -v soho-btaudio >/dev/null && exec soho-btaudio start; \
            pidof bluealsad bluealsa >/dev/null && exit; D=bluealsa; command -v bluealsad >/dev/null && D=bluealsad; \
            $D -p a2dp-sink >/tmp/bluealsa.log 2>&1 &");
        sh("command -v soho-btaudio >/dev/null && exit; \
            pidof bluealsa-aplay >/dev/null || bluealsa-aplay >/tmp/bluealsa-aplay.log 2>&1 &");
    } else {
        let _ = Command::new("bluetoothctl").args(["power", "off"]).status();
        sh("killall bluealsa-aplay bluealsad bluealsa 2>/dev/null");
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

/// Bytes of "02:11:22:33:44:55" in the order Bluetooth wants them (reversed)
fn parse_address(a: &str) -> Option<[u8; 6]> {
    let v: Vec<u8> = a.trim().split(':').map(|p| u8::from_str_radix(p, 16).ok()).collect::<Option<_>>()?;
    let mut b: [u8; 6] = v.try_into().ok()?;
    b.reverse();
    Some(b)
}

/// Set the public address of hci0 over the kernel's management socket. A
/// controller that only has the chip maker's default address stays unusable
/// ("unconfigured") until this is done.
pub fn set_address(a: &str) -> Result<(), String> {
    const AF_BLUETOOTH: i32 = 31;
    const BTPROTO_HCI: i32 = 1;
    const SET_PUBLIC_ADDRESS: u16 = 0x0039;
    let addr = parse_address(a).ok_or("bad address")?;
    let os = |w: &str| format!("{w}: {}", std::io::Error::last_os_error());
    unsafe {
        let fd = libc::socket(AF_BLUETOOTH, libc::SOCK_RAW | libc::SOCK_CLOEXEC, BTPROTO_HCI);
        if fd < 0 {
            return Err(os("socket"));
        }
        // struct sockaddr_hci: family, device (none), channel (control)
        let sa: [u16; 3] = [AF_BLUETOOTH as u16, 0xffff, 3];
        if libc::bind(fd, sa.as_ptr() as *const libc::sockaddr, 6) < 0 {
            return Err(os("bind"));
        }
        let tv = libc::timeval { tv_sec: 10, tv_usec: 0 };
        libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_RCVTIMEO, &tv as *const _ as *const _, std::mem::size_of_val(&tv) as u32);
        let mut p = Vec::new();
        for v in [SET_PUBLIC_ADDRESS, 0, 6] {
            p.extend_from_slice(&v.to_le_bytes()); // opcode, index hci0, length
        }
        p.extend_from_slice(&addr);
        if libc::write(fd, p.as_ptr() as *const _, p.len()) != p.len() as isize {
            return Err(os("write"));
        }
        // wait for the answer to our command: event 1 = complete, 2 = status
        let mut b = [0u8; 512];
        for _ in 0..50 {
            let n = libc::read(fd, b.as_mut_ptr() as *mut _, b.len());
            if n < 0 {
                return Err(os("no answer"));
            }
            let ev = u16::from_le_bytes([b[0], b[1]]);
            if n >= 9 && (ev == 1 || ev == 2) && u16::from_le_bytes([b[6], b[7]]) == SET_PUBLIC_ADDRESS {
                return if b[8] == 0 { Ok(()) } else { Err(format!("refused, status {:#04x}", b[8])) };
            }
        }
    }
    Err("no answer".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn address() {
        assert_eq!(parse_address("02:11:22:33:44:55"), Some([0x55, 0x44, 0x33, 0x22, 0x11, 0x02]));
        assert_eq!(parse_address("02:11"), None);
    }
}
