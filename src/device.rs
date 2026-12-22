//! F800 hardware: the f800-drm fbdev (/dev/fb0, ARGB8888), the Goodix touch
//! screen and the power key (evdev), and the backlight.

use slint::platform::software_renderer::{PremultipliedRgbaColor, TargetPixel};
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::sync::mpsc::Sender;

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

pub struct FrameBuffer {
    _file: File,
    ptr: *mut Bgra,
    len: usize,
    pub width: usize,
    pub height: usize,
    /// pixels per line
    pub stride: usize,
}

fn sysfs(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

impl FrameBuffer {
    pub fn open(dev: &str) -> std::io::Result<FrameBuffer> {
        let name = dev.rsplit('/').next().unwrap_or("fb0");
        let base = format!("/sys/class/graphics/{name}");
        let bad = |m: &str| std::io::Error::new(std::io::ErrorKind::Other, m.to_string());
        let size = sysfs(&format!("{base}/virtual_size")).ok_or_else(|| bad("no virtual_size"))?;
        let (w, h) = size.split_once(',').ok_or_else(|| bad("bad virtual_size"))?;
        let (width, height): (usize, usize) =
            (w.parse().map_err(|_| bad("bad width"))?, h.parse().map_err(|_| bad("bad height"))?);
        let bpp: usize = sysfs(&format!("{base}/bits_per_pixel")).and_then(|s| s.parse().ok()).unwrap_or(32);
        if bpp != 32 {
            return Err(bad("frame buffer is not 32 bpp"));
        }
        let stride_bytes: usize =
            sysfs(&format!("{base}/stride")).and_then(|s| s.parse().ok()).unwrap_or(width * 4);
        let file = OpenOptions::new().read(true).write(true).open(dev)?;
        let bytes = stride_bytes * height;
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                bytes,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        Ok(FrameBuffer {
            _file: file,
            ptr: ptr as *mut Bgra,
            len: bytes / 4,
            width,
            height,
            stride: stride_bytes / 4,
        })
    }

    pub fn pixels(&mut self) -> &mut [Bgra] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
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
        let (w, h, stride) = (self.width, self.height, self.stride);
        let dst = self.pixels();
        for &(x, y, rw, rh) in rects {
            let (x1, y1) = ((x + rw).min(w), (y + rh).min(h));
            for line in y..y1 {
                dst[line * stride + x..line * stride + x1].copy_from_slice(&src[line * w + x..line * w + x1]);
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
const ABS_MT_POSITION_X: u16 = 0x35;
const ABS_MT_POSITION_Y: u16 = 0x36;
const BTN_TOUCH: u16 = 0x14a;
const KEY_POWER: u16 = 116;

pub enum Input {
    Touch { x: f32, y: f32, down: bool },
    Power { down: bool },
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

/// Starts one reader thread per relevant input device. Touch coordinates are
/// scaled to the screen size.
pub fn start_input<T: Send + 'static>(
    width: f32,
    height: f32,
    tx: Sender<T>,
    wrap: fn(Input) -> T,
) {
    for i in 0..16 {
        let path = format!("/dev/input/event{i}");
        let Ok(f) = File::open(&path) else { continue };
        let name = device_name(&f).to_lowercase();
        let touch = name.contains("goodix") || name.contains("touch");
        let power = has_key(&f, KEY_POWER);
        if !touch && !power {
            continue;
        }
        let rx_range = abs_range(&f, ABS_X).unwrap_or((0, width as i32 - 1));
        let ry_range = abs_range(&f, ABS_Y).unwrap_or((0, height as i32 - 1));
        let tx = tx.clone();
        eprintln!("f800-ha: input {path} ({name}) touch={touch} power={power} x={rx_range:?} y={ry_range:?}");
        std::thread::spawn(move || {
            let mut f = f;
            let mut buf = [0u8; EVENT_SIZE * 32];
            let (mut x, mut y, mut down, mut moved, mut changed) = (0i32, 0i32, false, false, false);
            let scale = |v: i32, (lo, hi): (i32, i32), size: f32| {
                ((v - lo) as f32 / (hi - lo) as f32 * size).clamp(0.0, size - 1.0)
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
                        (EV_ABS, ABS_X) | (EV_ABS, ABS_MT_POSITION_X) => {
                            x = value;
                            moved = true;
                        }
                        (EV_ABS, ABS_Y) | (EV_ABS, ABS_MT_POSITION_Y) => {
                            y = value;
                            moved = true;
                        }
                        (EV_KEY, BTN_TOUCH) => {
                            down = value != 0;
                            changed = true;
                        }
                        (EV_KEY, KEY_POWER) if value != 2 => {
                            let _ = tx.send(wrap(Input::Power { down: value == 1 }));
                        }
                        (EV_SYN, 0) if touch && (moved || changed) => {
                            let _ = tx.send(wrap(Input::Touch {
                                x: scale(x, rx_range, width),
                                y: scale(y, ry_range, height),
                                down,
                            }));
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

const BL: &str = "/sys/class/backlight/f800-backlight";

pub fn backlight_power(on: bool) {
    let _ = std::fs::write(format!("{BL}/bl_power"), if on { "0" } else { "4" });
}

pub fn backlight_level(level: u32) {
    let _ = std::fs::write(format!("{BL}/brightness"), level.to_string());
}

pub fn backlight_read() -> u32 {
    sysfs(&format!("{BL}/brightness")).and_then(|s| s.parse().ok()).unwrap_or(255)
}
