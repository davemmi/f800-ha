//! F800 Home Assistant wall panel: Slint (software renderer) on the f800-drm
//! fbdev, Home Assistant over WebSocket, Wiener Linien departures.
//!
//!   f800-ha                         run on the device (/dev/fb0, evdev)
//!   f800-ha --screenshot out.ppm    render one frame to a file (host test)
//!          [--wait SECONDS] [--demo] [--config FILE]...

mod clock;
mod config;
mod device;
mod alarm;
mod audio;
mod bt;
mod cal;
mod ha;
mod info;
mod mqtt;
mod status;
mod wl;

use config::Config;
use device::Input;
use ha::EntityState;
use serde_json::{json, Value};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{PointerEventButton, WindowAdapter, WindowEvent};
use slint::{LogicalPosition, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

slint::include_modules!();

/// Scale that makes the layout fit: made for 1024x600 landscape, or
/// 667x1067 portrait (Kindle Fire HD 7: 800x1280 at 1.2).
fn auto_scale(w: u32, h: u32) -> f32 {
    let (lw, lh) = if h > w { (666.0, 1060.0) } else { (1024.0, 600.0) };
    (w as f32 / lw).min(h as f32 / lh).max(0.5)
}

const ROTATE_SAVE: &str = "/data/f800-ha.rotate";

enum Msg {
    Input(Input),
    Mqtt(mqtt::ToUi),
    Status(status::Status),
    /// new volume after a volume key, for the display
    Volume(u32),
    Ha(ha::Event),
    Wl(wl::Event),
}

struct Platform {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
}

impl slint::platform::Platform for Platform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }
}

/// a set-temperature press not yet confirmed by Home Assistant
struct Pending {
    target: f64,
    pressed: Instant,
    sent: Option<Instant>,
}

struct Panel {
    cfg: Config,
    states: HashMap<String, EntityState>,
    forecast: Vec<Value>,
    pending: Vec<Option<Pending>>,
    calls: Sender<ha::Call>,
    lines: Vec<wl::Line>,
    lines_at: Option<i64>,
    wl_error: Option<String>,
    /// light shown in the dimmer menu
    menu: usize,
    cal: cal::Cal,
    /// range asked for and not answered yet
    cal_asked: Option<(i64, i64)>,
    alarm: alarm::Alarm,
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

fn deg(v: f64, decimals: usize) -> String {
    let s = format!("{v:.decimals$}").replace('.', ",");
    format!("{}°", s.replace('-', "–"))
}

fn mm(v: f64) -> String {
    format!("{:.1} mm", v).replace('.', ",")
}

/// the most frequent condition; ties go to the more notable one
fn main_condition(list: &[&Value]) -> String {
    const ORDER: [&str; 15] = [
        "lightning-rainy", "lightning", "hail", "pouring", "snowy", "snowy-rainy", "rainy", "fog",
        "exceptional", "windy-variant", "windy", "cloudy", "partlycloudy", "sunny", "clear-night",
    ];
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for f in list {
        let c = f["condition"].as_str().unwrap_or("");
        match counts.iter_mut().find(|(k, _)| *k == c) {
            Some(e) => e.1 += 1,
            None => counts.push((c, 1)),
        }
    }
    let rank = |c: &str| ORDER.iter().position(|o| *o == c).unwrap_or(ORDER.len());
    counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then(rank(b.0).cmp(&rank(a.0))))
        .map(|(c, _)| c.to_string())
        .unwrap_or_default()
}

fn usable(st: Option<&EntityState>) -> Option<&EntityState> {
    st.filter(|s| !matches!(s.state.as_str(), "unavailable" | "unknown" | ""))
}

fn weather_icon(cond: &str) -> &'static str {
    match cond {
        "sunny" => "\u{f185}",
        "clear-night" => "\u{f186}",
        "rainy" | "pouring" => "\u{f043}",
        "snowy" | "snowy-rainy" | "hail" => "\u{f2dc}",
        "lightning" | "lightning-rainy" => "\u{f0e7}",
        _ => "\u{f0c2}",
    }
}

fn weather_text(cond: &str) -> &'static str {
    match cond {
        "sunny" => "Sonnig",
        "clear-night" => "Klar",
        "partlycloudy" => "Teilweise bewölkt",
        "cloudy" => "Bewölkt",
        "rainy" => "Regen",
        "pouring" => "Starkregen",
        "snowy" => "Schnee",
        "snowy-rainy" => "Schneeregen",
        "hail" => "Hagel",
        "lightning" => "Gewitter",
        "lightning-rainy" => "Gewitter, Regen",
        "fog" => "Nebel",
        "windy" | "windy-variant" => "Windig",
        "exceptional" => "Unwetter",
        _ => "",
    }
}

impl Panel {
    fn climate_target(&self, i: usize) -> Option<f64> {
        if let Some(p) = &self.pending[i] {
            return Some(p.target);
        }
        let st = usable(self.states.get(&self.cfg.climates[i].id))?;
        num(&st.attrs.get("temperature").cloned().unwrap_or(Value::Null))
    }

    fn climates(&self) -> Vec<ClimateItem> {
        self.cfg
            .climates
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let st = usable(self.states.get(&e.id));
                let attr = |k: &str| st.and_then(|s| s.attrs.get(k)).and_then(num);
                let action = st.and_then(|s| s.attrs.get("hvac_action")).and_then(|v| v.as_str()).unwrap_or("");
                let off = st.map(|s| s.state == "off").unwrap_or(false);
                let status = if st.is_none() {
                    "nicht erreichbar"
                } else if off {
                    "aus"
                } else {
                    match action {
                        "heating" => "heizt",
                        "idle" => "Leerlauf",
                        "off" => "aus",
                        "" => "",
                        _ => action,
                    }
                };
                ClimateItem {
                    name: e.name.clone().into(),
                    current: attr("current_temperature").map(|v| deg(v, 1)).unwrap_or("—".into()).into(),
                    target: self.climate_target(i).map(|v| deg(v, 1)).unwrap_or("—".into()).into(),
                    status: status.into(),
                    heating: action == "heating",
                    available: st.is_some() && !off,
                }
            })
            .collect()
    }

    fn light(&self, e: &config::Entity) -> LightItem {
        let st = usable(self.states.get(&e.id));
        let bri = st.and_then(|s| s.attrs.get("brightness")).and_then(num);
        let dimmable = st
            .and_then(|s| s.attrs.get("supported_color_modes"))
            .and_then(|v| v.as_array())
            .map(|m| m.iter().any(|x| x.as_str() != Some("onoff")))
            .unwrap_or(false);
        LightItem {
            name: e.name.clone().into(),
            on: st.map(|s| s.state == "on").unwrap_or(false),
            available: st.is_some(),
            dimmable,
            brightness: bri.map(|b| (b * 100.0 / 255.0).round() as i32).unwrap_or(0).clamp(0, 100),
        }
    }

    fn action(&self) -> Option<ActionItem> {
        let (e, status) = self.cfg.action.as_ref()?;
        let st = usable(self.states.get(&e.id));
        let running = st.is_some_and(|s| e.id.starts_with("script.") && s.state == "on");
        let power = status.as_ref().and_then(|id| usable(self.states.get(id))).map(|s| s.state.as_str());
        let text = if running {
            "läuft …".to_string()
        } else {
            match power {
                Some("on") => "Steckdose an".to_string(),
                Some("off") => "Steckdose aus".to_string(),
                _ => String::new(),
            }
        };
        Some(ActionItem { name: e.name.clone().into(), status: text.into(), running, available: st.is_some() })
    }

    fn departures(&self) -> Vec<DepartureItem> {
        let mut last_stop = String::new();
        self.lines
            .iter()
            .map(|l| {
                let stop = if l.stop != last_stop { l.stop.clone() } else { String::new() };
                last_stop = l.stop.clone();
                let times = if l.countdowns.is_empty() {
                    "—".to_string()
                } else {
                    l.countdowns
                        .iter()
                        .map(|&c| if c <= 0 { "jetzt".to_string() } else { c.to_string() })
                        .collect::<Vec<_>>()
                        .join(" · ")
                };
                DepartureItem {
                    stop: stop.into(),
                    line: l.line.clone().into(),
                    tram: l.tram,
                    towards: l.towards.clone().into(),
                    times: times.into(),
                }
            })
            .collect()
    }

    fn wl_status(&self) -> String {
        match (&self.wl_error, self.lines_at) {
            (Some(e), _) => e.clone(),
            (None, Some(t)) => format!("Abfahrten in Minuten · Stand {}", clock::time_string(&clock::local(t))),
            _ => String::new(),
        }
    }

    /// the hourly forecast with local time, from the current hour on
    fn hourly(&self) -> Vec<(clock::Local, &Value)> {
        let now = clock::unix_now();
        self.forecast
            .iter()
            .filter_map(|f| {
                let t = f["datetime"].as_str().and_then(clock::iso_unix)?;
                (t + 3600 > now).then(|| (clock::local(t), f))
            })
            .collect()
    }

    /// three days (today first) summed up from the hourly forecast
    fn daily(&self) -> Vec<ForecastItem> {
        let hours = self.hourly();
        let mut days: Vec<((i64, u32, u32), u32, Vec<&Value>, Vec<&Value>)> = Vec::new();
        for (l, f) in &hours {
            let key = (l.year, l.month, l.day);
            if days.last().map(|d| d.0) != Some(key) {
                days.push((key, l.weekday, Vec::new(), Vec::new()));
            }
            let d = days.last_mut().unwrap();
            d.2.push(f);
            if (7..=19).contains(&l.hour) {
                d.3.push(f);
            }
        }
        let today = clock::local(clock::unix_now());
        days.into_iter()
            .take(3)
            .map(|(key, wd, all, day)| {
                let temps: Vec<f64> = all.iter().filter_map(|f| num(&f["temperature"])).collect();
                let hi = temps.iter().cloned().fold(f64::MIN, f64::max);
                let lo = temps.iter().cloned().fold(f64::MAX, f64::min);
                let rain: f64 = all.iter().filter_map(|f| num(&f["precipitation"])).sum();
                let pick = if day.is_empty() { &all } else { &day };
                ForecastItem {
                    day: if key == (today.year, today.month, today.day) {
                        "Heute".into()
                    } else {
                        clock::short_weekday(wd).into()
                    },
                    icon: weather_icon(&main_condition(pick)).into(),
                    hi: if temps.is_empty() { String::new() } else { deg(hi.round(), 0) }.into(),
                    lo: if temps.is_empty() { String::new() } else { deg(lo.round(), 0) }.into(),
                    rain: if rain >= 0.1 { mm(rain) } else { "trocken".into() }.into(),
                }
            })
            .collect()
    }

    /// the next 24 hours
    fn hours(&self) -> Vec<HourItem> {
        self.hourly()
            .into_iter()
            .take(24)
            .map(|(l, f)| {
                let cond = f["condition"].as_str().unwrap_or("");
                let night = l.hour < 7 || l.hour >= 17;
                let rain = num(&f["precipitation"]).unwrap_or(0.0);
                HourItem {
                    time: format!("{:02}:00", l.hour).into(),
                    icon: if night && (cond == "sunny" || cond == "clear-night") {
                        weather_icon("clear-night")
                    } else {
                        weather_icon(cond)
                    }
                    .into(),
                    temp: num(&f["temperature"]).map(|t| deg(t.round(), 0)).unwrap_or_default().into(),
                    rain: if rain >= 0.1 { mm(rain) } else { String::new() }.into(),
                    wet: rain >= 0.1,
                }
            })
            .collect()
    }

    fn cal_ids(&self) -> Vec<String> {
        self.cfg.calendars.iter().map(|e| e.id.clone()).collect()
    }

    /// ask Home Assistant for the events of the shown range (a bit more, so
    /// paging through days and weeks needs fewer requests)
    fn cal_fetch(&mut self) {
        let (a, b) = self.cal.range();
        if let Some((fa, fb)) = self.cal.fetched {
            if fa <= a && b <= fb {
                return;
            }
        }
        if self.cfg.calendars.is_empty() {
            return;
        }
        let (from, to) = (a - 7, (b + 7).max(a + 42));
        if self.cal_asked == Some((from, to)) {
            return;
        }
        self.cal_asked = Some((from, to));
        let at = |d: i64| {
            let t = d * 86_400;
            clock::iso_utc(t - clock::utc_offset(t))
        };
        let _ = self.calls.send(ha::Call {
            domain: "calendar",
            service: "get_events",
            entity: self.cal_ids().join(","),
            data: json!({ "start_date_time": at(from), "end_date_time": at(to) }),
            response: Some(format!("cal:{from}:{to}")),
        });
    }

    fn cal_response(&mut self, tag: &str, value: &Value) {
        let mut parts = tag.split(':').skip(1).map(|v| v.parse::<i64>().unwrap_or(0));
        let (from, to) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
        let ids = self.cal_ids();
        self.cal.set_events(value, &ids);
        self.cal.fetched = Some((from, to));
        if self.cal_asked == Some((from, to)) {
            self.cal_asked = None;
        }
    }

    fn cal_refresh(&self, app: &App) {
        const COLORS: [(u8, u8, u8); 4] = [(0x4f, 0x9d, 0xde), (0xe0, 0x8a, 0x3c), (0x6c, 0xc0, 0x6a), (0xc0, 0x6a, 0xc0)];
        let color = |i: usize| {
            let (r, g, b) = COLORS[i % COLORS.len()];
            slint::Color::from_rgb_u8(r, g, b)
        };
        let c = &self.cal;
        let today = clock::local_days(clock::unix_now());
        let item = |e: &cal::Event, day: i64| CalEvent {
            time: cal::time_label(e, day).into(),
            title: e.title.as_str().into(),
            color: color(e.cal).into(),
        };
        app.set_cal_mode(c.mode);
        app.set_cal_title(c.title().into());
        let (a, b) = c.range();
        let loaded = c.fetched.is_some_and(|(fa, fb)| fa <= a && b <= fb);
        app.set_cal_status(
            if self.cfg.calendars.is_empty() {
                "Kein Kalender eingestellt (calendar=… in /data/f800-ha.conf)"
            } else if !loaded {
                "Lade Termine …"
            } else {
                ""
            }
            .into(),
        );
        let events_of = |day: i64| -> Vec<CalEvent> {
            if !loaded {
                return Vec::new();
            }
            c.on_day(day).into_iter().map(|e| item(e, day)).collect()
        };
        match c.mode {
            cal::DAY => app.set_cal_day(ModelRc::new(VecModel::from(events_of(c.anchor)))),
            cal::WEEK => {
                let days: Vec<WeekDay> = (a..b)
                    .map(|d| {
                        let (_, m, day) = clock::civil_from_days(d);
                        WeekDay {
                            label: format!("{} {}.{}.", clock::short_weekday(clock::weekday_of(d)), day, m).into(),
                            today: d == today,
                            events: ModelRc::new(VecModel::from(events_of(d))),
                        }
                    })
                    .collect();
                app.set_cal_week(ModelRc::new(VecModel::from(days)));
            }
            _ => {
                let (_, month, _) = clock::civil_from_days(c.anchor);
                let cells: Vec<MonthCell> = (a..b)
                    .enumerate()
                    .map(|(i, d)| {
                        let (_, m, day) = clock::civil_from_days(d);
                        let mut ev = events_of(d);
                        let more = if ev.len() > 2 { format!("+{}", ev.len() - 2) } else { String::new() };
                        ev.truncate(2);
                        MonthCell {
                            day: day.to_string().into(),
                            row: (i / 7) as i32,
                            col: (i % 7) as i32,
                            inmonth: m == month,
                            today: d == today,
                            events: ModelRc::new(VecModel::from(ev)),
                            more: more.into(),
                        }
                    })
                    .collect();
                app.set_cal_month(ModelRc::new(VecModel::from(cells)));
            }
        }
    }

    fn alarm_refresh(&self, app: &App) {
        let a = &self.alarm;
        app.set_alarm_on(a.on);
        app.set_alarm_time(a.time().into());
        app.set_alarm_repeat(a.repeat);
        app.set_alarm_next(a.next_text().into());
        app.set_alarm_ringing(a.ringing);
    }

    fn refresh(&self, app: &App) {
        app.set_climates(ModelRc::new(VecModel::from(self.climates())));
        app.set_lights(ModelRc::new(VecModel::from(
            self.cfg.lights.iter().map(|e| self.light(e)).collect::<Vec<_>>(),
        )));
        if let Some(e) = self.cfg.lights.get(self.menu) {
            app.set_dimmer(self.light(e));
        }
        if let Some(a) = self.action() {
            app.set_action(a);
        }
        app.set_has_action(self.cfg.action.is_some());
        if let Some(w) = usable(self.states.get(&self.cfg.weather)) {
            app.set_weather_icon(weather_icon(&w.state).into());
            app.set_weather_text(weather_text(&w.state).into());
            app.set_weather_temp(
                w.attrs.get("temperature").and_then(num).map(|v| deg(v, 1)).unwrap_or_default().into(),
            );
            let mut detail = Vec::new();
            if let Some(v) = w.attrs.get("apparent_temperature").and_then(num) {
                detail.push(format!("gefühlt {}", deg(v, 0)));
            }
            if let Some(v) = w.attrs.get("wind_speed").and_then(num) {
                detail.push(format!("Wind {} km/h", v.round()));
            }
            if let Some(v) = w.attrs.get("wind_gust_speed").and_then(num) {
                detail.push(format!("Böen {} km/h", v.round()));
            }
            if let Some(v) = w.attrs.get("humidity").and_then(num) {
                detail.push(format!("Feuchte {} %", v.round()));
            }
            // two lines of two entries each
            let lines: Vec<String> = detail.chunks(2).map(|c| c.join(" · ")).collect();
            app.set_weather_detail(lines.join("\n").into());
        }
        app.set_forecast(ModelRc::new(VecModel::from(self.daily())));
        let hours = self.hours();
        let rows: Vec<HourLine> = hours
            .chunks(app.get_hours_per_row().max(1) as usize)
            .map(|c| HourLine { hours: ModelRc::new(VecModel::from(c.to_vec())) })
            .collect();
        app.set_hour_rows(ModelRc::new(VecModel::from(rows)));
    }

    fn refresh_departures(&self, app: &App) {
        app.set_departures(ModelRc::new(VecModel::from(self.departures())));
        app.set_wl_status(self.wl_status().into());
    }

    /// send debounced temperature changes, drop confirmed or stale ones
    fn tick_pending(&mut self) -> bool {
        let mut changed = false;
        for i in 0..self.pending.len() {
            let Some(p) = &mut self.pending[i] else { continue };
            if p.sent.is_none() && p.pressed.elapsed() > Duration::from_millis(700) {
                let _ = self.calls.send(ha::Call {
                    domain: "climate",
                    service: "set_temperature",
                    entity: self.cfg.climates[i].id.clone(),
                    data: json!({ "temperature": p.target }),
                    ..Default::default()
                });
                p.sent = Some(Instant::now());
            }
            let target = p.target;
            let confirmed = self
                .states
                .get(&self.cfg.climates[i].id)
                .and_then(|s| s.attrs.get("temperature"))
                .and_then(num)
                .is_some_and(|t| (t - target).abs() < 0.01);
            let stale = p.sent.is_some_and(|s| s.elapsed() > Duration::from_secs(10));
            if (p.sent.is_some() && confirmed) || stale {
                self.pending[i] = None;
                changed = true;
            }
        }
        changed
    }
}

fn demo_states(p: &mut Panel) {
    let demo = json!({
        "climate.living_room": {"s": "heat", "a": {"current_temperature": 23.0, "temperature": 23.0, "hvac_action": "idle", "target_temp_step": 0.5, "min_temp": 5, "max_temp": 25}},
        "climate.bedroom": {"s": "heat", "a": {"current_temperature": 20.5, "temperature": 21.0, "hvac_action": "heating", "target_temp_step": 0.5, "min_temp": 4, "max_temp": 35}},
        "light.living_room": {"s": "unavailable", "a": {}},
        "light.hallway": {"s": "off", "a": {"supported_color_modes": ["brightness"]}},
        "light.bedroom": {"s": "on", "a": {"brightness": 246, "supported_color_modes": ["brightness"]}},
        "script.coffee_machine": {"s": "off", "a": {}},
        "switch.coffee_plug": {"s": "off", "a": {}},
        "weather.geosphere_next": {"s": "cloudy", "a": {"temperature": 1.2, "apparent_temperature": -8.2, "wind_speed": 37.3, "wind_gust_speed": 58.7, "humidity": 87}}
    });
    for (id, v) in demo.as_object().unwrap() {
        p.states.insert(
            id.clone(),
            EntityState {
                state: v["s"].as_str().unwrap().into(),
                attrs: v["a"].as_object().unwrap().clone(),
            },
        );
    }
    let start = clock::unix_now() / 3600 * 3600;
    let conds = ["cloudy", "snowy-rainy", "rainy", "partlycloudy", "sunny", "cloudy"];
    p.forecast = (0..54)
        .map(|h| {
            let t = start + h * 3600;
            let l = clock::local(t);
            let temp = 3.0 + 3.0 * (((l.hour as f64) - 9.0) / 24.0 * std::f64::consts::TAU).cos() * -1.0 + h as f64 * 0.05;
            let cond = conds[(h as usize / 5) % conds.len()];
            let wet = cond.contains("rain");
            json!({"datetime": format!("{}", clock::iso_utc(t)), "condition": cond, "temperature": temp,
                   "precipitation": if wet { 0.3 } else { 0.0 }})
        })
        .collect();
}


fn write_ppm(path: &str, px: &[device::Bgra], w: usize, h: usize) -> std::io::Result<()> {
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    for p in &px[..w * h] {
        out.extend_from_slice(&[p.r, p.g, p.b]);
    }
    std::fs::write(path, out)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (mut screenshot, mut wait, mut demo, mut configs) = (None, 0u64, false, Vec::new());
    let mut ring = false; // test: ring the alarm right away
    let mut clicks: Vec<(f32, f32)> = Vec::new();
    let mut mqtt_only = false;
    let mut size = (1024u32, 600u32); // screenshot size
    let mut test_status = false;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--screenshot" => screenshot = args.next(),
            "--wait" => wait = args.next().and_then(|s| s.parse().ok()).unwrap_or(0),
            "--demo" => demo = true,
            "--ring" => ring = true,
            "--config" => configs.extend(args.next()),
            // host test: only the MQTT device, UI commands printed
            "--mqtt-only" => mqtt_only = true,
            // give the screen back to the text console
            // give the Bluetooth controller its address: --bt-address 02:11:22:33:44:55
            "--bt-address" => {
                let r = args.next().ok_or("address missing".to_string()).and_then(|a| bt::set_address(&a));
                println!("bt-address: {}", r.as_ref().map(|_| "ok").unwrap_or_else(|e| e.as_str()));
                std::process::exit(r.is_err() as i32);
            }
            "--text-mode" => return device::console_graphics(false),
            // host test: battery, Bluetooth and volume display
            "--test-status" => test_status = true,
            "--size" => {
                if let Some((w, h)) = args.next().and_then(|s| {
                    let (w, h) = s.split_once('x')?;
                    Some((w.parse().ok()?, h.parse().ok()?))
                }) {
                    size = (w, h);
                }
            }
            // host test: tap at x,y after --wait (repeatable)
            "--click" => clicks.extend(args.next().and_then(|s| {
                let (x, y) = s.split_once(',')?;
                Some((x.parse().ok()?, y.parse().ok()?))
            })),
            _ => {
                eprintln!("usage: f800-ha [--screenshot FILE [--size WxH] [--wait S] [--demo]] [--config FILE]...");
                std::process::exit(2);
            }
        }
    }
    if configs.is_empty() {
        configs = vec!["/etc/f800-ha.conf".into(), "/data/f800-ha.conf".into()];
    }
    let mut cfg = Config::load(&configs.iter().map(|s| s.as_str()).collect::<Vec<_>>());
    // rotation chosen on the panel wins over the configuration
    if let Some(r) = std::fs::read_to_string(ROTATE_SAVE).ok().and_then(|s| s.trim().parse::<u32>().ok()) {
        if r < 360 && r % 90 == 0 && screenshot.is_none() {
            cfg.rotate = r;
        }
    }
    audio::init(cfg.audio.clone());
    if mqtt_only {
        let (tx, rx) = mpsc::channel::<mqtt::ToUi>();
        let d = std::sync::Arc::new(std::sync::Mutex::new(mqtt::Display { on: true, level: 200 }));
        let c = cfg.mqtt.clone();
        std::thread::spawn(move || mqtt::run(c, d, tx, |m| m));
        for m in rx {
            let mqtt::ToUi::Display { on, level } = m;
            println!("UI display on={on:?} level={level:?}");
        }
        return;
    }

    let window = MinimalSoftwareWindow::new(if screenshot.is_some() {
        RepaintBufferType::NewBuffer
    } else {
        RepaintBufferType::ReusedBuffer
    });
    slint::platform::set_platform(Box::new(Platform { window: window.clone(), start: Instant::now() }))
        .expect("platform");
    let app = App::new().expect("ui");
    let mut fb = screenshot.is_none().then(|| device::FrameBuffer::open("/dev/fb0", cfg.rotate).expect("/dev/fb0"));
    if let Some(fb) = &fb {
        size = (fb.width as u32, fb.height as u32);
    }
    let scale = if cfg.scale > 0.0 { cfg.scale } else { auto_scale(size.0, size.1) };
    window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: scale });
    window.set_size(slint::PhysicalSize::new(size.0, size.1));
    app.set_has_audio(screenshot.is_some() || device::has_audio());
    app.show().expect("show");

    let (tx, rx) = mpsc::channel::<Msg>();
    let (call_tx, call_rx) = mpsc::channel::<ha::Call>();
    let panel = Rc::new(RefCell::new(Panel {
        pending: (0..cfg.climates.len()).map(|_| None).collect(),
        cfg: cfg.clone(),
        states: HashMap::new(),
        forecast: Vec::new(),
        calls: call_tx,
        lines: Vec::new(),
        lines_at: None,
        wl_error: None,
        menu: 0,
        cal: cal::Cal::new(),
        cal_asked: None,
        alarm: alarm::Alarm::load(cfg.alarm_volume),
    }));

    if demo {
        demo_states(&mut panel.borrow_mut());
        app.set_ha_ok(true);
        app.set_ha_status("verbunden (Demo)".into());
    } else {
        let (t, ids) = (tx.clone(), cfg.entity_ids());
        let (url, token, weather) = (cfg.ha_url.clone(), cfg.ha_token.clone(), cfg.weather.clone());
        std::thread::spawn(move || ha::run(url, token, ids, weather, t, Msg::Ha, call_rx));
    }
    {
        let (t, stops, interval) = (tx.clone(), cfg.wl_stops.clone(), cfg.wl_interval);
        std::thread::spawn(move || wl::run(stops, interval, t, Msg::Wl));
    }
    panel.borrow().refresh(&app);

    // UI callbacks
    {
        let (p, a) = (panel.clone(), app.as_weak());
        app.on_climate_step(move |i, delta| {
            let mut pb = p.borrow_mut();
            let i = i as usize;
            let Some(base) = pb.climate_target(i) else { return };
            let st = pb.states.get(&pb.cfg.climates[i].id);
            let attr = |k: &str, d: f64| st.and_then(|s| s.attrs.get(k)).and_then(num).unwrap_or(d);
            let (step, lo, hi) = (attr("target_temp_step", 0.5), attr("min_temp", 5.0), attr("max_temp", 30.0));
            let target = ((base + delta as f64 * step) / step).round() * step;
            pb.pending[i] = Some(Pending { target: target.clamp(lo, hi), pressed: Instant::now(), sent: None });
            if let Some(a) = a.upgrade() {
                pb.refresh(&a);
            }
        });
    }
    {
        let p = panel.clone();
        app.on_light_toggle(move |i| {
            let pb = p.borrow();
            let _ = pb.calls.send(ha::Call {
                domain: "light",
                service: "toggle",
                entity: pb.cfg.lights[i as usize].id.clone(),
                data: json!({}),
                ..Default::default()
            });
        });
    }
    {
        let p = panel.clone();
        app.on_dimmer_set(move |v| {
            let pb = p.borrow();
            if let Some(d) = pb.cfg.lights.get(pb.menu) {
                let _ = pb.calls.send(ha::Call {
                    domain: "light",
                    service: "turn_on",
                    entity: d.id.clone(),
                    data: json!({ "brightness_pct": v }),
                    ..Default::default()
                });
            }
        });
    }

    {
        let p = panel.clone();
        app.on_action_run(move || {
            let pb = p.borrow();
            let Some((e, _)) = &pb.cfg.action else { return };
            let (domain, service) = match e.id.split('.').next().unwrap_or("") {
                "script" => ("script", "turn_on"),
                "scene" => ("scene", "turn_on"),
                "button" => ("button", "press"),
                "input_button" => ("input_button", "press"),
                "automation" => ("automation", "trigger"),
                _ => ("homeassistant", "turn_on"),
            };
            let _ = pb.calls.send(ha::Call { domain, service, entity: e.id.clone(), data: json!({}), ..Default::default() });
        });
    }
    {
        let (p, a) = (panel.clone(), app.as_weak());
        app.on_light_menu(move |i| {
            let mut pb = p.borrow_mut();
            pb.menu = i as usize;
            if let Some(a) = a.upgrade() {
                pb.refresh(&a);
            }
        });
    }
    {
        let p = panel.clone();
        app.on_dimmer_toggle(move || {
            let pb = p.borrow();
            if let Some(d) = pb.cfg.lights.get(pb.menu) {
                let _ = pb.calls.send(ha::Call {
                    domain: "light",
                    service: "toggle",
                    entity: d.id.clone(),
                    data: json!({}),
                    ..Default::default()
                });
            }
        });
    }
    // calendar
    {
        let (p, a) = (panel.clone(), app.as_weak());
        app.on_cal_show(move || {
            let mut pb = p.borrow_mut();
            pb.cal.mode = cal::DAY;
            pb.cal.anchor = clock::local_days(clock::unix_now());
            pb.cal.fetched = None; // always fresh when opened
            pb.cal_asked = None;
            pb.cal_fetch();
            if let Some(a) = a.upgrade() {
                pb.cal_refresh(&a);
            }
        });
        let (p, a) = (panel.clone(), app.as_weak());
        app.on_cal_mode_set(move |m| {
            let mut pb = p.borrow_mut();
            pb.cal.mode = m;
            pb.cal_fetch();
            if let Some(a) = a.upgrade() {
                pb.cal_refresh(&a);
            }
        });
        let (p, a) = (panel.clone(), app.as_weak());
        app.on_cal_nav(move |d| {
            let mut pb = p.borrow_mut();
            pb.cal.nav(d);
            pb.cal_fetch();
            if let Some(a) = a.upgrade() {
                pb.cal_refresh(&a);
            }
        });
        let (p, a) = (panel.clone(), app.as_weak());
        app.on_cal_pick(move |i| {
            let mut pb = p.borrow_mut();
            let (from, _) = pb.cal.range();
            pb.cal.anchor = from + i as i64;
            pb.cal.mode = cal::DAY;
            pb.cal_fetch();
            if let Some(a) = a.upgrade() {
                pb.cal_refresh(&a);
            }
        });
    }
    // alarm clock
    {
        let (p, a) = (panel.clone(), app.as_weak());
        app.on_alarm_adjust(move |h, m| {
            let mut pb = p.borrow_mut();
            pb.alarm.adjust(h, m);
            if let Some(a) = a.upgrade() {
                pb.alarm_refresh(&a);
            }
        });
        let (p, a) = (panel.clone(), app.as_weak());
        app.on_alarm_repeat_set(move |r| {
            let mut pb = p.borrow_mut();
            pb.alarm.set_repeat(r);
            if let Some(a) = a.upgrade() {
                pb.alarm_refresh(&a);
            }
        });
        let (p, a) = (panel.clone(), app.as_weak());
        app.on_alarm_toggle(move || {
            let mut pb = p.borrow_mut();
            pb.alarm.toggle();
            if let Some(a) = a.upgrade() {
                pb.alarm_refresh(&a);
                if pb.alarm.on {
                    a.set_alarm_open(false);
                }
            }
        });
        let (p, a) = (panel.clone(), app.as_weak());
        app.on_alarm_stop(move || {
            let mut pb = p.borrow_mut();
            pb.alarm.stop();
            if let Some(a) = a.upgrade() {
                pb.alarm_refresh(&a);
            }
        });
        let (p, a) = (panel.clone(), app.as_weak());
        app.on_alarm_snooze(move || {
            let mut pb = p.borrow_mut();
            pb.alarm.snooze();
            if let Some(a) = a.upgrade() {
                pb.alarm_refresh(&a);
            }
        });
    }
    if ring {
        panel.borrow_mut().alarm.ring();
    }
    panel.borrow().alarm_refresh(&app);
    {
        let a = app.as_weak();
        app.on_info_show(move || {
            if let Some(a) = a.upgrade() {
                a.set_info_text(info::text(&a.get_ha_status()).into());
            }
        });
    }
    let sleep_req = Rc::new(std::cell::Cell::new(false));
    {
        let r = sleep_req.clone();
        app.on_screen_off(move || r.set(true));
    }
    // brightness from the display menu (percent), applied by the device loop
    let level_req: Rc<std::cell::Cell<Option<u32>>> = Rc::new(std::cell::Cell::new(None));
    {
        let r = level_req.clone();
        app.on_display_set(move |pct| r.set(Some(pct.clamp(1, 100) as u32)));
    }
    let (status_tx, status_rx) = mpsc::channel::<status::Cmd>();
    {
        let t = status_tx.clone();
        app.on_bt_toggle(move || {
            let _ = t.send(status::Cmd::ToggleBt);
        });
        let t = status_tx.clone();
        app.on_mic_toggle(move || {
            let _ = t.send(status::Cmd::ToggleMic);
        });
    }
    if screenshot.is_none() {
        let t = tx.clone();
        std::thread::spawn(move || status::run(t, Msg::Status, status_rx));
    } else {
        drop(status_rx);
    }
    {
        let t = status_tx.clone();
        app.on_bt_pair(move || {
            let _ = t.send(status::Cmd::PairBt);
        });
    }
    app.set_can_pair(screenshot.is_some() || bt::can_pair());
    {
        // a quarter turn, then start over: everything depends on the size
        let next = (cfg.rotate + 90) % 360;
        app.on_rotate(move || {
            use std::os::unix::process::CommandExt;
            if std::fs::write(ROTATE_SAVE, next.to_string()).is_ok() {
                let e = std::process::Command::new("/proc/self/exe").args(std::env::args().skip(1)).exec();
                eprintln!("f800-ha: restart: {e}");
            }
        });
    }
    app.on_wifi_rejoin(|| {
        std::thread::spawn(|| {
            let _ = std::process::Command::new("wifi-client").arg("restart").status();
        });
    });
    app.on_reboot(|| {
        let _ = std::process::Command::new("reboot").spawn();
    });

    // screenshot mode: collect data for a while, render once, exit
    if let Some(path) = screenshot {
        let until = Instant::now() + Duration::from_secs(wait);
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(m) => handle(&app, &panel, m),
                Err(_) => break,
            }
        }
        for &(x, y) in &clicks {
            let position = LogicalPosition::new(x / scale, y / scale);
            let button = PointerEventButton::Left;
            window.dispatch_event(WindowEvent::PointerMoved { position });
            window.dispatch_event(WindowEvent::PointerPressed { position, button });
            window.dispatch_event(WindowEvent::PointerReleased { position, button });
            window.dispatch_event(WindowEvent::PointerExited);
        }
        if !clicks.is_empty() {
            // let debounced calls go out and their results come back
            let until = Instant::now() + Duration::from_millis(2500);
            while Instant::now() < until {
                if panel.borrow_mut().tick_pending() {
                    panel.borrow().refresh(&app);
                }
                if let Ok(m) = rx.recv_timeout(Duration::from_millis(100)) {
                    handle(&app, &panel, m);
                }
            }
        }
        let now = clock::local(clock::unix_now());
        app.set_time(clock::time_string(&now).into());
        app.set_date(clock::date_string(&now).into());
        app.set_date_short(clock::date_short(&now).into());
        if test_status {
            let st = status::Status { wifi: 2, bt: Some(true), bt_name: Some("Poco F5".into()), mic: None, battery: Some((64, true)) };
            handle(&app, &panel, Msg::Status(st));
            handle(&app, &panel, Msg::Volume(45));
        }
        slint::platform::update_timers_and_animations();
        let mut buf = vec![device::Bgra::default(); (size.0 * size.1) as usize];
        window.draw_if_needed(|r| {
            r.render(&mut buf, size.0 as usize);
        });
        write_ppm(&path, &buf, size.0 as usize, size.1 as usize).expect("write screenshot");
        return;
    }

    let mut fb = fb.take().expect("frame buffer");
    eprintln!("f800-ha: fb0 {}x{} rotate {} scale {scale:.3}", fb.width, fb.height, cfg.rotate);
    device::console_graphics(true);
    let (width, height) = fb.screen_size();
    device::start_input(
        device::InputSetup {
            width,
            height,
            rotate: cfg.rotate,
            touch_map: cfg.touch_map.clone(),
            power_invert: cfg.power_invert,
        },
        tx.clone(),
        Msg::Input,
    );

    // backlight level: the last one set (panel or Home Assistant), else the current
    const BL_SAVE: &str = "/data/f800-ha.bl";
    let mut normal_level = std::fs::read_to_string(BL_SAVE)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|v| (1..=255).contains(v))
        .unwrap_or_else(device::backlight_read);
    device::backlight_level(normal_level);
    let display = std::sync::Arc::new(std::sync::Mutex::new(mqtt::Display { on: true, level: normal_level }));
    if !cfg.mqtt.host.is_empty() {
        let (t, d, c) = (tx.clone(), display.clone(), cfg.mqtt.clone());
        std::thread::spawn(move || mqtt::run(c, d, t, Msg::Mqtt));
    }
    // volume keys: amixer takes a moment, so it runs beside the UI
    let (vol_tx, vol_rx) = mpsc::channel::<i32>();
    if device::has_audio() {
        let t = tx.clone();
        std::thread::spawn(move || {
            while let Ok(first) = vol_rx.recv() {
                let steps = first + vol_rx.try_iter().sum::<i32>();
                let (vol, unmuted) = audio::get();
                let v = (vol.unwrap_or(50) as i32 + 5 * steps).clamp(0, 100) as u32;
                audio::set_volume(v);
                if unmuted == Some(false) && steps > 0 {
                    audio::set_muted(false);
                }
                let _ = t.send(Msg::Volume(v));
                if let Ok(more) = vol_rx.recv_timeout(Duration::from_secs(1)) {
                    // still turning: save later
                    let v = (v as i32 + 5 * more).clamp(0, 100) as u32;
                    audio::set_volume(v);
                    let _ = t.send(Msg::Volume(v));
                }
                audio::save();
            }
        });
    }
    drop(tx);

    let mut frame = vec![device::Bgra::default(); fb.width * fb.height];
    let mut volume_at: Option<Instant> = None;
    let mut has_vsync = true;
    let mut screen_on = true;
    let mut dimmed = false;
    let mut swallow_touch = false;
    let mut touch_down = false;
    let mut last_touch = Instant::now();
    let mut power_pressed: Option<Instant> = None;
    let mut minute = String::new();
    let mut info_at = Instant::now();
    let mut t_alarm = Instant::now();
    let start = Instant::now();

    loop {
        slint::platform::update_timers_and_animations();
        if let Some(pct) = level_req.take() {
            normal_level = (pct * 255 / 100).clamp(1, 255);
            dimmed = false;
            device::backlight_level(normal_level);
            let _ = std::fs::write(BL_SAVE, normal_level.to_string());
        }
        app.set_display_level(((normal_level * 100 + 127) / 255).clamp(1, 100) as i32);
        *display.lock().unwrap() = mqtt::Display { on: screen_on, level: normal_level };

        let now = clock::local(clock::unix_now());
        let t = clock::time_string(&now);
        if t != minute {
            app.set_time(t.as_str().into());
            app.set_date(clock::date_string(&now).into());
        app.set_date_short(clock::date_short(&now).into());
            minute = t;
            panel.borrow().refresh_departures(&app);
        }
        if panel.borrow_mut().tick_pending() {
            panel.borrow().refresh(&app);
        }
        if panel.borrow_mut().alarm.tick() {
            let p = panel.borrow();
            p.alarm_refresh(&app);
            if p.alarm.ringing {
                // wake the screen at full brightness, close whatever menu is open
                app.set_alarm_open(false);
                app.set_cal_open(false);
                app.set_info_open(false);
                app.set_display_open(false);
                app.set_dimmer_open(false);
                app.set_hours_open(false);
                screen_on = true;
                dimmed = false;
                device::backlight_level(normal_level);
                device::backlight_power(true);
                window.request_redraw();
                last_touch = Instant::now();
            }
        }
        if t_alarm.elapsed() > Duration::from_secs(20) {
            // "klingelt morgen 07:00" moves on with the clock
            panel.borrow().alarm_refresh(&app);
            t_alarm = Instant::now();
        }
        if volume_at.is_some_and(|t| t.elapsed() > Duration::from_secs(2)) {
            volume_at = None;
            app.set_volume_shown(false);
        }
        if sleep_req.replace(false) && screen_on && !panel.borrow().alarm.ringing {
            screen_on = false;
            device::backlight_power(false);
        }
        if app.get_info_open() && info_at.elapsed() > Duration::from_secs(2) {
            app.set_info_text(info::text(&app.get_ha_status()).into());
            info_at = Instant::now();
        }
        if cfg.dim_after > 0 && screen_on && !dimmed && last_touch.elapsed() > Duration::from_secs(cfg.dim_after * 60) {
            device::backlight_level(cfg.dim_level);
            dimmed = true;
        }

        if screen_on {
            // draw into RAM, then copy only the changed rectangles to the screen
            let mut rects = Vec::new();
            window.draw_if_needed(|r| {
                let region = r.render(&mut frame, fb.width);
                rects = region
                    .iter()
                    .map(|(p, s)| (p.x.max(0) as usize, p.y.max(0) as usize, s.width as usize, s.height as usize))
                    .collect();
            });
            if !rects.is_empty() {
                if has_vsync {
                    has_vsync = fb.wait_vsync();
                }
                fb.copy_rects(&frame, &rects);
            }
        }

        let wait = if window.has_active_animations() {
            Duration::from_millis(16)
        } else {
            slint::platform::duration_until_next_timer_update()
                .unwrap_or(Duration::from_millis(250))
                .min(Duration::from_millis(250))
        };
        let msg = match rx.recv_timeout(wait) {
            Ok(m) => m,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        match msg {
            Msg::Input(Input::Power { down: true }) => power_pressed = Some(Instant::now()),
            Msg::Input(Input::Power { down: false }) => {
                // as f800-ui: only a press seen by the panel counts. Plugging
                // in the power starts the supply through the same line (PD21),
                // and its release must not turn the screen off.
                let Some(pressed) = power_pressed.take() else { continue };
                if start.elapsed() < Duration::from_secs(15) {
                    continue;
                }
                let held = pressed.elapsed();
                if panel.borrow().alarm.ringing {
                    // the power key also silences the alarm
                    let mut p = panel.borrow_mut();
                    p.alarm.stop();
                    p.alarm_refresh(&app);
                    continue;
                }
                // with the charger plugged in the device would start again at once
                let on_charger = status::battery().is_some_and(|(_, charging)| charging);
                if held > Duration::from_secs(2) && cfg.power_off && !on_charger {
                    let _ = std::process::Command::new("poweroff").status();
                } else {
                    screen_on = !screen_on;
                    device::backlight_power(screen_on);
                    if screen_on {
                        window.request_redraw();
                        last_touch = Instant::now();
                    }
                }
            }
            Msg::Input(Input::Volume(d)) => {
                let _ = vol_tx.send(d);
            }
            Msg::Input(Input::Touch { x, y, down }) => {
                last_touch = Instant::now();
                if dimmed {
                    device::backlight_level(normal_level);
                    dimmed = false;
                    swallow_touch = down;
                }
                if !screen_on && down {
                    screen_on = true;
                    device::backlight_power(true);
                    window.request_redraw();
                    swallow_touch = true;
                }
                if swallow_touch {
                    if !down {
                        swallow_touch = false;
                    }
                    continue;
                }
                let position = LogicalPosition::new(x / scale, y / scale);
                let button = PointerEventButton::Left;
                if down && !touch_down {
                    window.dispatch_event(WindowEvent::PointerMoved { position });
                    window.dispatch_event(WindowEvent::PointerPressed { position, button });
                } else if down {
                    window.dispatch_event(WindowEvent::PointerMoved { position });
                } else if touch_down {
                    window.dispatch_event(WindowEvent::PointerReleased { position, button });
                    window.dispatch_event(WindowEvent::PointerExited);
                }
                touch_down = down;
            }
            Msg::Mqtt(mqtt::ToUi::Display { on, level }) => {
                if let Some(l) = level {
                    normal_level = l;
                    dimmed = false;
                    device::backlight_level(l);
                    let _ = std::fs::write(BL_SAVE, l.to_string());
                }
                if let Some(on) = on {
                    if on != screen_on {
                        screen_on = on;
                        device::backlight_power(on);
                        if on {
                            window.request_redraw();
                            last_touch = Instant::now();
                        }
                    }
                }
            }
            m => {
                if matches!(m, Msg::Volume(_)) {
                    volume_at = Some(Instant::now());
                }
                handle(&app, &panel, m)
            }
        }
    }
}

fn handle(app: &App, panel: &Rc<RefCell<Panel>>, m: Msg) {
    let mut p = panel.borrow_mut();
    match m {
        Msg::Ha(ha::Event::Status { ok, text }) => {
            app.set_ha_ok(ok);
            app.set_ha_status(SharedString::from(text));
        }
        Msg::Ha(ha::Event::Response { tag, value }) => {
            if tag.starts_with("cal:") {
                p.cal_response(&tag, &value);
                p.cal_refresh(app);
            }
        }
        Msg::Ha(ha::Event::States(s)) => {
            p.states = s;
            p.refresh(app);
        }
        Msg::Ha(ha::Event::Forecast(f)) => {
            p.forecast = f;
            p.refresh(app);
        }
        Msg::Wl(wl::Event::Departures(lines)) => {
            p.lines = lines;
            p.lines_at = Some(clock::unix_now());
            p.wl_error = None;
            p.refresh_departures(app);
        }
        Msg::Wl(wl::Event::Error(e)) => {
            // keep showing the last departures; say why they are not fresh
            p.wl_error = Some(if p.lines.is_empty() { e } else { format!("Abfahrten veraltet: {e}") });
            p.refresh_departures(app);
        }
        Msg::Status(st) => {
            app.set_has_battery(st.battery.is_some());
            if let Some((level, charging)) = st.battery {
                app.set_battery_level(level as i32);
                app.set_battery_charging(charging);
            }
            app.set_bt_name(st.bt_name.unwrap_or_default().into());
            app.set_wifi_level(st.wifi);
            app.set_has_bt(st.bt.is_some());
            app.set_bt_on(st.bt.unwrap_or(false));
            app.set_has_mic(st.mic.is_some());
            app.set_mic_on(st.mic.unwrap_or(false));
        }
        Msg::Volume(v) => {
            app.set_volume(v as i32);
            app.set_volume_shown(true);
        }
        Msg::Input(_) | Msg::Mqtt(_) => {}
    }
}
