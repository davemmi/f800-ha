//! The panel hardware: the fbdev /dev/fb0 (ARGB8888 or RGB565, optionally
//! rotated), touch screen and power key (evdev), and the backlight. Made for
//! the F800, also runs on other tablets (Kindle Fire HD 7 "soho").

use slint::platform::software_renderer::{PremultipliedRgbaColor, TargetPixel};
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::sync::mpsc::Sender;
use std::sync::OnceLock;

/// One fbdev pixel: ARGB8888 little endian = B, G, R, A in memory.
/// Alpha must stay 255: transparent pixels would show the video plane below.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Bgra {
    pub b: u8,
    pub g: u8,
    pub r: u8,
    pub a: u8,
}

impl TargetPixel for Bgra {
    fn blend(&mut self, c: PremultipliedRgbaColor) {
        let a = (u8::MAX - c.alpha) as u16;
        self.r = (self.r as u16 * a / 255) as u8 + c.red;
        self.g = (self.g as u16 * a / 255) as u8 + c.green;
        self.b = (self.b as u16 * a / 255) as u8 + c.blue;
        self.a = 255;
    }
    fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        Bgra { b, g, r, a: 255 }
    }
}

/// Is this program installed? (tells which hardware features are there)
fn have(cmd: &str) -> bool {
    ["/usr/sbin", "/usr/bin", "/sbin", "/bin"].iter().any(|d| std::path::Path::new(d).join(cmd).exists())
}

/// sound card with its mixer: alarm clock, volume, microphone
pub fn has_audio() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| have("amixer") && crate::audio::card_present())
}

pub fn has_bluetooth() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| have("bluetoothctl"))
}

/// Text consoles keep drawing over the panel unless told to stop.
pub fn console_graphics(on: bool) {
    const KDSETMODE: u64 = 0x4b3a;
    if let Ok(f) = OpenOptions::new().read(true).write(true).open("/dev/tty1") {
        unsafe { libc::ioctl(f.as_raw_fd(), KDSETMODE as _, on as libc::c_long) };
    }
}

pub struct FrameBuffer {
    _file: File,
    ptr: *mut u8,
    len: usize,
    /// size as the UI sees it, after rotation
    pub width: usize,
    pub height: usize,
    /// size of the screen memory
    phys_w: usize,
    phys_h: usize,
    stride: usize, // bytes
    bpp: usize,    // bytes per pixel: 2 or 4
    rotate: u32,
}

fn sysfs(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

/// UI pixel (x, y) -> screen pixel, for a w x h screen memory; the picture is
/// turned clockwise by `rotate` degrees
pub fn to_screen(rotate: u32, w: usize, h: usize, x: usize, y: usize) -> (usize, usize) {
    match rotate {
        90 => (w - 1 - y, x),
        180 => (w - 1 - x, h - 1 - y),
        270 => (y, h - 1 - x),
        _ => (x, y),
    }
}

/// the reverse, for touch positions (0..w, 0..h)
pub fn from_screen(rotate: u32, w: f32, h: f32, x: f32, y: f32) -> (f32, f32) {
    match rotate {
        90 => (y, w - 1.0 - x),
        180 => (w - 1.0 - x, h - 1.0 - y),
        270 => (h - 1.0 - y, x),
        _ => (x, y),
    }
}

impl FrameBuffer {
    pub fn open(dev: &str, rotate: u32) -> std::io::Result<FrameBuffer> {
        let name = dev.rsplit('/').next().unwrap_or("fb0");
        let base = format!("/sys/class/graphics/{name}");
        let bad = |m: &str| std::io::Error::new(std::io::ErrorKind::Other, m.to_string());
        let size = sysfs(&format!("{base}/virtual_size")).ok_or_else(|| bad("no virtual_size"))?;
        let (w, h) = size.split_once(',').ok_or_else(|| bad("bad virtual_size"))?;
        let (phys_w, phys_h): (usize, usize) =
            (w.parse().map_err(|_| bad("bad width"))?, h.parse().map_err(|_| bad("bad height"))?);
        let bits: usize = sysfs(&format!("{base}/bits_per_pixel")).and_then(|s| s.parse().ok()).unwrap_or(32);
        if bits != 32 && bits != 16 {
            return Err(bad("frame buffer is neither 32 nor 16 bpp"));
        }
        let bpp = bits / 8;
        let stride: usize =
            sysfs(&format!("{base}/stride")).and_then(|s| s.parse().ok()).unwrap_or(phys_w * bpp);
        let file = OpenOptions::new().read(true).write(true).open(dev)?;
        let len = stride * phys_h;
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        let turned = rotate == 90 || rotate == 270;
        let (width, height) = if turned { (phys_h, phys_w) } else { (phys_w, phys_h) };
        Ok(FrameBuffer { _file: file, ptr: ptr as *mut u8, len, width, height, phys_w, phys_h, stride, bpp, rotate })
    }

    /// Wait for the next vertical blank (FBIO_WAITFORVSYNC); false if the
    /// driver does not support it.
    pub fn wait_vsync(&self) -> bool {
        const FBIO_WAITFORVSYNC: u64 = (1 << 30) | (4 << 16) | ((b'F' as u64) << 8) | 0x20;
        let arg: u32 = 0;
        unsafe { libc::ioctl(self._file.as_raw_fd(), FBIO_WAITFORVSYNC as _, &arg) == 0 }
    }

    /// Copy finished rectangles from a RAM frame (width = self.width) to the
    /// screen, so the screen never shows a frame half drawn.
    pub fn copy_rects(&mut self, src: &[Bgra], rects: &[(usize, usize, usize, usize)]) {
        let mem = unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) };
        blit(mem, self.stride, self.bpp, self.rotate, self.phys_w, self.phys_h, src, rects);
    }
}

/// see FrameBuffer::copy_rects
#[allow(clippy::too_many_arguments)]
pub fn blit(
    mem: &mut [u8],
    stride: usize,
    bpp: usize,
    rotate: u32,
    phys_w: usize,
    phys_h: usize,
    src: &[Bgra],
    rects: &[(usize, usize, usize, usize)],
) {
    let turned = rotate == 90 || rotate == 270;
    let (w, h) = if turned { (phys_h, phys_w) } else { (phys_w, phys_h) };
    for &(x, y, rw, rh) in rects {
        let (x1, y1) = ((x + rw).min(w), (y + rh).min(h));
        if x >= x1 {
            continue;
        }
        for line in y..y1 {
            let row = &src[line * w + x..line * w + x1];
            // first pixel and the byte step to its right-hand neighbour
            let (sx, sy) = to_screen(rotate, phys_w, phys_h, x, line);
            let mut at = (sy * stride + sx * bpp) as isize;
            let step = match rotate {
                90 => stride as isize,
                180 => -(bpp as isize),
                270 => -(stride as isize),
                _ => bpp as isize,
            };
            for p in row {
                let o = at as usize;
                if bpp == 2 {
                    let v = ((p.r as u16 >> 3) << 11) | ((p.g as u16 >> 2) << 5) | (p.b as u16 >> 3);
                    mem[o..o + 2].copy_from_slice(&v.to_le_bytes());
                } else {
                    mem[o..o + 4].copy_from_slice(&[p.b, p.g, p.r, p.a]);
                }
                at += step;
            }
        }
    }
}

// ---- evdev ----------------------------------------------------------------

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_ABS: u16 = 3;
const ABS_X: u16 = 0;
const ABS_Y: u16 = 1;
const BTN_TOUCH: u16 = 0x14a;
const KEY_POWER: u16 = 116;
const KEY_VOLUMEDOWN: u16 = 114;
const KEY_VOLUMEUP: u16 = 115;

pub enum Input {
    Touch { x: f32, y: f32, down: bool },
    Power { down: bool },
    /// volume key: +1 or -1, repeats while held
    Volume(i32),
}

/// struct input_event: struct timeval (two C longs), u16 type, u16 code, s32 value
const EVENT_SIZE: usize = 2 * std::mem::size_of::<libc::c_long>() + 8;

fn ioc_read(nr: u64, size: u64) -> u64 {
    (2u64 << 30) | (size << 16) | ((b'E' as u64) << 8) | nr
}

fn device_name(f: &File) -> String {
    let mut buf = [0u8; 128];
    let req = ioc_read(0x06, buf.len() as u64); // EVIOCGNAME
    let n = unsafe { libc::ioctl(f.as_raw_fd(), req as _, buf.as_mut_ptr()) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf8_lossy(&buf[..buf.iter().position(|&b| b == 0).unwrap_or(n as usize)]).into_owned()
}

/// (minimum, maximum) of an absolute axis
fn abs_range(f: &File, axis: u16) -> Option<(i32, i32)> {
    let mut info = [0i32; 6];
    let req = ioc_read(0x40 + axis as u64, 24); // EVIOCGABS
    let r = unsafe { libc::ioctl(f.as_raw_fd(), req as _, info.as_mut_ptr()) };
    (r >= 0 && info[2] > info[1]).then_some((info[1], info[2]))
}

fn has_key(f: &File, key: u16) -> bool {
    let mut bits = [0u8; 96];
    let req = ioc_read(0x20 + EV_KEY as u64, bits.len() as u64); // EVIOCGBIT(EV_KEY)
    let r = unsafe { libc::ioctl(f.as_raw_fd(), req as _, bits.as_mut_ptr()) };
    r > 0 && bits[key as usize / 8] & (1 << (key % 8)) != 0
}

pub struct InputSetup {
    /// size of the unrotated screen
    pub width: f32,
    pub height: f32,
    pub rotate: u32,
    /// "swap", "flipx", "flipy"
    pub touch_map: String,
    pub power_invert: bool,
}

impl FrameBuffer {
    pub fn screen_size(&self) -> (f32, f32) {
        (self.phys_w as f32, self.phys_h as f32)
    }
}

/// Starts one reader thread per relevant input device. Touch coordinates are
/// scaled to the screen size and follow the picture's rotation.
pub fn start_input<T: Send + 'static>(
    setup: InputSetup,
    tx: Sender<T>,
    wrap: fn(Input) -> T,
) {
    for i in 0..16 {
        let path = format!("/dev/input/event{i}");
        let Ok(f) = File::open(&path) else { continue };
        let name = device_name(&f).to_lowercase();
        let touch = has_key(&f, BTN_TOUCH) && abs_range(&f, ABS_X).is_some();
        let power = has_key(&f, KEY_POWER);
        let volume = has_key(&f, KEY_VOLUMEUP) || has_key(&f, KEY_VOLUMEDOWN);
        if !touch && !power && !volume {
            continue;
        }
        let rx_range = abs_range(&f, ABS_X).unwrap_or((0, setup.width as i32 - 1));
        let ry_range = abs_range(&f, ABS_Y).unwrap_or((0, setup.height as i32 - 1));
        let tx = tx.clone();
        eprintln!("f800-ha: input {path} ({name}) touch={touch} power={power} x={rx_range:?} y={ry_range:?}");
        let (width, height, rotate) = (setup.width, setup.height, setup.rotate);
        let (swap, flipx, flipy) = (
            setup.touch_map.contains("swap"),
            setup.touch_map.contains("flipx"),
            setup.touch_map.contains("flipy"),
        );
        let invert = setup.power_invert;
        std::thread::spawn(move || {
            let mut f = f;
            let mut buf = [0u8; EVENT_SIZE * 32];
            let (mut x, mut y, mut down, mut moved, mut changed) = (0i32, 0i32, false, false, false);
            // touch position -> UI position
            let place = |x: i32, y: i32| {
                let unit = |v: i32, (lo, hi): (i32, i32)| ((v - lo) as f32 / (hi - lo) as f32).clamp(0.0, 1.0);
                let (mut u, mut v) = (unit(x, rx_range), unit(y, ry_range));
                if swap {
                    std::mem::swap(&mut u, &mut v);
                }
                if flipx {
                    u = 1.0 - u;
                }
                if flipy {
                    v = 1.0 - v;
                }
                from_screen(rotate, width, height, u * (width - 1.0), v * (height - 1.0))
            };
            loop {
                let n = match f.read(&mut buf) {
                    Ok(n) if n >= EVENT_SIZE => n,
                    _ => return,
                };
                for ev in buf[..n].chunks_exact(EVENT_SIZE) {
                    let o = EVENT_SIZE - 8;
                    let typ = u16::from_ne_bytes([ev[o], ev[o + 1]]);
                    let code = u16::from_ne_bytes([ev[o + 2], ev[o + 3]]);
                    let value = i32::from_ne_bytes([ev[o + 4], ev[o + 5], ev[o + 6], ev[o + 7]]);
                    match (typ, code) {
                        (EV_ABS, ABS_X) => {
                            x = value;
                            moved = true;
                        }
                        (EV_ABS, ABS_Y) => {
                            y = value;
                            moved = true;
                        }
                        (EV_KEY, BTN_TOUCH) => {
                            down = value != 0;
                            changed = true;
                        }
                        (EV_KEY, KEY_POWER) if value != 2 => {
                            let _ = tx.send(wrap(Input::Power { down: (value == 1) != invert }));
                        }
                        (EV_KEY, KEY_VOLUMEUP) if value != 0 => {
                            let _ = tx.send(wrap(Input::Volume(1)));
                        }
                        (EV_KEY, KEY_VOLUMEDOWN) if value != 0 => {
                            let _ = tx.send(wrap(Input::Volume(-1)));
                        }
                        (EV_SYN, 0) if touch && (moved || changed) => {
                            let (x, y) = place(x, y);
                            let _ = tx.send(wrap(Input::Touch { x, y, down }));
                            moved = false;
                            changed = false;
                        }
                        _ => {}
                    }
                }
            }
        });
    }
}

/// first backlight device and its highest level
fn backlight() -> &'static (String, u32) {
    static V: OnceLock<(String, u32)> = OnceLock::new();
    V.get_or_init(|| {
        let mut dirs: Vec<_> = std::fs::read_dir("/sys/class/backlight")
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path().to_string_lossy().into_owned())
            .collect();
        dirs.sort();
        let dir = dirs.into_iter().next().unwrap_or_default();
        let max = sysfs(&format!("{dir}/max_brightness")).and_then(|s| s.parse().ok()).filter(|&m| m > 0).unwrap_or(255);
        (dir, max)
    })
}

/// (screen on, last level in driver units)
static LIGHT: std::sync::Mutex<(bool, u32)> = std::sync::Mutex::new((true, 0));

/// Some drivers (lp855x) ignore bl_power, so the level goes to 0 as well.
pub fn backlight_power(on: bool) {
    let (dir, max) = backlight();
    let mut l = LIGHT.lock().unwrap();
    l.0 = on;
    let level = if !on { 0 } else if l.1 == 0 { *max } else { l.1 };
    if on {
        let _ = std::fs::write(format!("{dir}/bl_power"), "0");
    }
    let _ = std::fs::write(format!("{dir}/brightness"), level.to_string());
    if !on {
        let _ = std::fs::write(format!("{dir}/bl_power"), "4");
    }
}

/// level 1..255, whatever range the driver uses; kept for later while off
pub fn backlight_level(level: u32) {
    let (dir, max) = backlight();
    let v = ((level * max + 127) / 255).clamp(1, *max);
    let mut l = LIGHT.lock().unwrap();
    l.1 = v;
    if l.0 {
        let _ = std::fs::write(format!("{dir}/brightness"), v.to_string());
    }
}

pub fn backlight_read() -> u32 {
    let (dir, max) = backlight();
    sysfs(&format!("{dir}/brightness"))
        .and_then(|s| s.parse::<u32>().ok())
        .map(|v| ((v * 255 + max / 2) / max).clamp(1, 255))
        .unwrap_or(255)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation() {
        // touching what was drawn at (x, y) must give (x, y) back
        let (w, h) = (800usize, 1280usize);
        for rot in [0, 90, 180, 270] {
            let (uw, uh) = if rot % 180 == 90 { (h, w) } else { (w, h) };
            for (x, y) in [(0, 0), (uw - 1, 0), (0, uh - 1), (uw - 1, uh - 1), (123, 456)] {
                let (sx, sy) = to_screen(rot, w, h, x, y);
                assert!(sx < w && sy < h);
                assert_eq!(from_screen(rot, w as f32, h as f32, sx as f32, sy as f32), (x as f32, y as f32));
            }
        }
        // 90 degrees clockwise: the UI's top left corner is at the screen's top right
        assert_eq!(to_screen(90, w, h, 0, 0), (w - 1, 0));
    }

    #[test]
    fn blit_matches_to_screen() {
        let (w, h) = (6usize, 10usize);
        for bpp in [2usize, 4] {
            for rot in [0, 90, 180, 270] {
                let (uw, uh) = if rot % 180 == 90 { (h, w) } else { (w, h) };
                let src: Vec<Bgra> = (0..uw * uh).map(|i| Bgra { b: 0, g: 0, r: (i as u8) << 3, a: 255 }).collect();
                let stride = w * bpp + 4;
                let mut mem = vec![0u8; stride * h];
                blit(&mut mem, stride, bpp, rot, w, h, &src, &[(1, 2, 3, 2)]);
                let mut n = 0;
                for y in 0..uh {
                    for x in 0..uw {
                        let (sx, sy) = to_screen(rot, w, h, x, y);
                        let o = sy * stride + sx * bpp;
                        let inside = (1..4).contains(&x) && (2..4).contains(&y);
                        let p = src[y * uw + x];
                        let want: Vec<u8> = if !inside {
                            vec![0; bpp]
                        } else if bpp == 2 {
                            (((p.r as u16) >> 3) << 11).to_le_bytes().to_vec()
                        } else {
                            vec![0, 0, p.r, 255]
                        };
                        assert_eq!(&mem[o..o + bpp], &want[..], "bpp {bpp} rot {rot} at {x},{y}");
                        n += inside as usize;
                    }
                }
                assert_eq!(n, 6);
            }
        }
    }
}
