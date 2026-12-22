//! Alarm clock: rings on the F800's speaker (or line out) with the display
//! on, until stopped on the panel. Kept in /data, so it survives a reboot.
//! Rings only with a set clock (NTP).

use crate::clock;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SAVE: &str = "/data/f800-ha.alarm";
const SOUND: &str = "/tmp/f800-alarm.wav";
/// rings at most this long, then stops by itself
const MAX_RING: Duration = Duration::from_secs(15 * 60);
pub const SNOOZE_MIN: i64 = 9;

pub const ONCE: i32 = 0;
#[allow(dead_code)]
pub const DAILY: i32 = 1;
pub const WEEKDAYS: i32 = 2;

pub struct Alarm {
    pub on: bool,
    pub hour: u32,
    pub minute: u32,
    pub repeat: i32,
    pub ringing: bool,
    volume: u32,
    ring_started: Option<Instant>,
    snooze_until: Option<i64>,
    /// (local day, minute of day) of the last ring, so a minute rings once
    last_fired: Option<(i64, u32)>,
    playing: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    /// mixer state before ringing: (volume %, unmuted, speaker on)
    saved_mixer: Option<(Option<u32>, Option<bool>, Option<bool>)>,
}

fn amixer(args: &[&str]) -> String {
    Command::new("amixer")
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// (volume %, switch on) of a simple control on the lineout card
fn mixer_get(ctl: &str) -> (Option<u32>, Option<bool>) {
    let o = amixer(&["-c", "lineout", "sget", ctl]);
    let mut vol = None;
    let mut sw = None;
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

/// a short beep pattern, 48 kHz stereo, written once to /tmp
fn write_sound() {
    if std::path::Path::new(SOUND).exists() {
        return;
    }
    let rate = 48_000u32;
    let mut samples: Vec<i16> = Vec::new();
    let tone = |ms: u32, freq: f32, samples: &mut Vec<i16>| {
        let n = rate * ms / 1000;
        for i in 0..n {
            let t = i as f32 / rate as f32;
            // 5 ms fade in and out against clicks
            let edge = (i.min(n - 1 - i) as f32 / (rate as f32 * 0.005)).min(1.0);
            let v = if freq > 0.0 { (t * freq * std::f32::consts::TAU).sin() * 0.7 * edge } else { 0.0 };
            let s = (v * i16::MAX as f32) as i16;
            samples.push(s);
            samples.push(s);
        }
    };
    for _ in 0..4 {
        tone(110, 1000.0, &mut samples);
        tone(70, 0.0, &mut samples);
    }
    tone(560, 0.0, &mut samples);
    let data: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    let mut wav = Vec::with_capacity(44 + data.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&2u16.to_le_bytes()); // stereo
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * 4).to_le_bytes());
    wav.extend_from_slice(&4u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
    wav.extend_from_slice(&data);
    let _ = std::fs::write(SOUND, wav);
}

impl Alarm {
    pub fn load(volume: u32) -> Alarm {
        let mut a = Alarm {
            on: false,
            hour: 7,
            minute: 0,
            repeat: ONCE,
            ringing: false,
            volume,
            ring_started: None,
            snooze_until: None,
            last_fired: None,
            playing: Arc::new(AtomicBool::new(false)),
            child: Arc::new(Mutex::new(None)),
            saved_mixer: None,
        };
        if let Ok(text) = std::fs::read_to_string(SAVE) {
            for line in text.lines() {
                let Some((k, v)) = line.split_once('=') else { continue };
                match k.trim() {
                    "on" => a.on = v.trim() == "1",
                    "hour" => a.hour = v.trim().parse().unwrap_or(7) % 24,
                    "minute" => a.minute = v.trim().parse().unwrap_or(0) % 60,
                    "repeat" => a.repeat = v.trim().parse().unwrap_or(ONCE).clamp(ONCE, WEEKDAYS),
                    _ => {}
                }
            }
        }
        a
    }

    fn save(&self) {
        let _ = std::fs::write(
            SAVE,
            format!("on={}\nhour={}\nminute={}\nrepeat={}\n", self.on as u8, self.hour, self.minute, self.repeat),
        );
    }

    pub fn time(&self) -> String {
        format!("{:02}:{:02}", self.hour, self.minute)
    }

    pub fn adjust(&mut self, hours: i32, minutes: i32) {
        let total = (self.hour as i32 * 60 + self.minute as i32 + hours * 60 + minutes).rem_euclid(24 * 60);
        self.hour = (total / 60) as u32;
        self.minute = (total % 60) as u32;
        self.snooze_until = None;
        self.save();
    }

    pub fn set_repeat(&mut self, r: i32) {
        self.repeat = r.clamp(ONCE, WEEKDAYS);
        self.save();
    }

    pub fn toggle(&mut self) {
        self.on = !self.on;
        self.snooze_until = None;
        if !self.on && self.ringing {
            self.stop();
        }
        self.save();
    }

    fn rings_on(&self, weekday: u32) -> bool {
        self.repeat != WEEKDAYS || weekday < 5
    }

    /// "heute 07:00", "morgen 07:00", "Mo 07:00" or "aus"
    pub fn next_text(&self) -> String {
        if !self.on {
            return "aus".into();
        }
        if let Some(t) = self.snooze_until {
            return format!("schlummert bis {}", clock::time_string(&clock::local(t)));
        }
        let now = clock::unix_now();
        let l = clock::local(now);
        let today = clock::local_days(now);
        let past = (l.hour, l.minute) >= (self.hour, self.minute);
        for add in 0..8 {
            if add == 0 && past {
                continue;
            }
            let day = today + add;
            if self.rings_on(clock::weekday_of(day)) {
                let when = match add {
                    0 => "heute".to_string(),
                    1 => "morgen".to_string(),
                    _ => clock::short_weekday(clock::weekday_of(day)).to_string(),
                };
                return format!("klingelt {when} {}", self.time());
            }
        }
        self.time()
    }

    /// call often; true when the alarm started or stopped ringing
    pub fn tick(&mut self) -> bool {
        let now = clock::unix_now();
        if self.ringing {
            if self.ring_started.is_some_and(|t| t.elapsed() > MAX_RING) {
                self.stop();
                return true;
            }
            return false;
        }
        if !self.on || !clock::is_set(now) {
            return false;
        }
        if let Some(t) = self.snooze_until {
            if now >= t {
                self.snooze_until = None;
                self.ring();
                return true;
            }
            return false;
        }
        let l = clock::local(now);
        let key = (clock::local_days(now), l.hour * 60 + l.minute);
        if (l.hour, l.minute) == (self.hour, self.minute)
            && self.rings_on(l.weekday)
            && self.last_fired != Some(key)
        {
            self.last_fired = Some(key);
            self.ring();
            return true;
        }
        false
    }

    pub fn ring(&mut self) {
        self.ringing = true;
        self.ring_started = Some(Instant::now());
        write_sound();
        // loud enough, unmuted, on the internal speaker; restored afterwards
        let (vol, unmuted) = mixer_get("Master");
        let (_, speaker) = mixer_get("Speaker");
        self.saved_mixer = Some((vol, unmuted, speaker));
        let target = vol.unwrap_or(0).max(self.volume);
        let _ = Command::new("amixer").args(["-q", "-c", "lineout", "sset", "Master", &format!("{target}%"), "unmute"]).status();
        let _ = Command::new("amixer").args(["-q", "-c", "lineout", "sset", "Speaker", "on"]).status();

        self.playing.store(true, Ordering::SeqCst);
        let (playing, child) = (self.playing.clone(), self.child.clone());
        std::thread::spawn(move || {
            while playing.load(Ordering::SeqCst) {
                let c = Command::new("aplay").args(["-q", SOUND]).spawn();
                let Ok(c) = c else {
                    std::thread::sleep(Duration::from_secs(1));
                    continue;
                };
                *child.lock().unwrap() = Some(c);
                // wait without holding the lock, so stop() can kill it
                loop {
                    std::thread::sleep(Duration::from_millis(100));
                    let mut g = child.lock().unwrap();
                    match g.as_mut().map(|c| c.try_wait()) {
                        Some(Ok(None)) => continue,
                        _ => {
                            *g = None;
                            break;
                        }
                    }
                }
            }
        });
    }

    fn silence(&mut self) {
        self.playing.store(false, Ordering::SeqCst);
        if let Some(mut c) = self.child.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        if let Some((vol, unmuted, speaker)) = self.saved_mixer.take() {
            if let Some(v) = vol {
                let _ = Command::new("amixer").args(["-q", "-c", "lineout", "sset", "Master", &format!("{v}%")]).status();
            }
            if unmuted == Some(false) {
                let _ = Command::new("amixer").args(["-q", "-c", "lineout", "sset", "Master", "mute"]).status();
            }
            if speaker == Some(false) {
                let _ = Command::new("amixer").args(["-q", "-c", "lineout", "sset", "Speaker", "off"]).status();
            }
        }
        self.ringing = false;
        self.ring_started = None;
    }

    /// stop ringing; a one-time alarm switches itself off
    pub fn stop(&mut self) {
        self.silence();
        self.snooze_until = None;
        if self.repeat == ONCE {
            self.on = false;
        }
        self.save();
    }

    pub fn snooze(&mut self) {
        self.silence();
        self.snooze_until = Some(clock::unix_now() + SNOOZE_MIN * 60);
    }
}
