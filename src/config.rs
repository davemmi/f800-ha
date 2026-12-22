//! key=value configuration: /etc/f800-ha.conf (defaults from the image), then
//! /data/f800-ha.conf (token and local changes; survives root fs updates).
//! A list key (climate, light) given in the later file replaces the earlier list.

#[derive(Clone, Debug)]
pub struct Entity {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub ha_url: String,
    pub ha_token: String,
    pub climates: Vec<Entity>,
    pub lights: Vec<Entity>,
    pub weather: String,
    /// button below the light tiles: (entity to run, label, entity whose state is shown)
    pub action: Option<(Entity, Option<String>)>,
    pub wl_stops: Vec<u32>,
    pub wl_interval: u64,
    /// minutes without touch before the backlight goes to `dim_level` (0 = never)
    /// MQTT broker for the F800's own entities in Home Assistant (empty = off)
    pub mqtt: crate::mqtt::Config,
    pub dim_after: u64,
    pub dim_level: u32,
    /// calendars for the calendar view (tap on the date)
    pub calendars: Vec<Entity>,
    /// alarm volume in percent (at least this loud while ringing)
    pub alarm_volume: u32,
    /// picture rotation in degrees clockwise: 0, 90, 180, 270
    pub rotate: u32,
    /// UI scale; 0 = fit the screen (1.0 on the F800)
    pub scale: f32,
    /// touch panel wiring: any of "swap", "flipx", "flipy" (before rotation)
    pub touch_map: String,
    /// the power key reports pressed and released the wrong way round
    pub power_invert: bool,
    /// a long press on the power key switches the device off
    pub power_off: bool,
    pub audio: crate::audio::Setup,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            ha_url: "ws://homeassistant.local:8123/api/websocket".into(),
            ha_token: String::new(),
            climates: Vec::new(),
            lights: Vec::new(),
            weather: String::new(),
            action: None,
            wl_stops: Vec::new(),
            wl_interval: 30,
            mqtt: crate::mqtt::Config {
                host: String::new(),
                port: 1883,
                user: String::new(),
                password: String::new(),
                prefix: "homeassistant".into(),
                slug: "f800".into(),
                name: "F800 Panel".into(),
                manufacturer: "BAUHN (ALDI)".into(),
                model: "Smart Display AIBCP-1225 (F800)".into(),
            },
            dim_after: 0,
            dim_level: 40,
            calendars: Vec::new(),
            alarm_volume: 80,
            rotate: 0,
            scale: 0.0,
            touch_map: String::new(),
            power_invert: false,
            power_off: true,
            audio: Default::default(),
        }
    }
}

fn entity(v: &str) -> Entity {
    match v.split_once('|') {
        Some((id, name)) => Entity { id: id.trim().into(), name: name.trim().into() },
        None => Entity { id: v.trim().into(), name: v.trim().into() },
    }
}

impl Config {
    pub fn load(paths: &[&str]) -> Config {
        let mut c = Config::default();
        for path in paths {
            let Ok(text) = std::fs::read_to_string(path) else { continue };
            let (mut climates_seen, mut lights_seen, mut calendars_seen) = (false, false, false);
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let Some((k, v)) = line.split_once('=') else { continue };
                let (k, v) = (k.trim(), v.trim());
                match k {
                    "ha_url" => c.ha_url = v.into(),
                    "ha_token" => c.ha_token = v.into(),
                    "climate" => {
                        if !climates_seen {
                            c.climates.clear();
                            climates_seen = true;
                        }
                        c.climates.push(entity(v));
                    }
                    "light" => {
                        if !lights_seen {
                            c.lights.clear();
                            lights_seen = true;
                        }
                        c.lights.push(entity(v));
                    }
                    "calendar" => {
                        if !calendars_seen {
                            c.calendars.clear();
                            calendars_seen = true;
                        }
                        c.calendars.push(entity(v));
                    }
                    "alarm_volume" => c.alarm_volume = v.parse().unwrap_or(80).clamp(10, 100),
                    "dimmer" => {} // old setting: every dimmable light has its menu now
                    "weather" => c.weather = v.into(),
                    // action=script.x|Label|switch.status_entity
                    "action" => {
                        c.action = if v.is_empty() {
                            None
                        } else {
                            let mut parts = v.splitn(3, '|').map(|p| p.trim().to_string());
                            let id = parts.next().unwrap_or_default();
                            let name = parts.next().filter(|n| !n.is_empty()).unwrap_or_else(|| id.clone());
                            let status = parts.next().filter(|n| !n.is_empty());
                            Some((Entity { id, name }, status))
                        }
                    }
                    "wl_stops" => {
                        c.wl_stops = v.split(',').filter_map(|s| s.trim().parse().ok()).collect()
                    }
                    "wl_interval" => c.wl_interval = v.parse().unwrap_or(30).max(15),
                    "mqtt_host" => c.mqtt.host = v.into(),
                    "mqtt_port" => c.mqtt.port = v.parse().unwrap_or(1883),
                    "mqtt_user" => c.mqtt.user = v.into(),
                    "mqtt_password" => c.mqtt.password = v.into(),
                    "mqtt_prefix" => c.mqtt.prefix = v.into(),
                    // slug|name|manufacturer|model of this device in Home Assistant
                    "device" => {
                        let mut parts = v.split('|').map(|p| p.trim().to_string());
                        let slug: String = parts
                            .next()
                            .unwrap_or_default()
                            .to_lowercase()
                            .chars()
                            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                            .collect();
                        if !slug.is_empty() {
                            c.mqtt.name = parts.next().filter(|n| !n.is_empty()).unwrap_or_else(|| slug.clone());
                            c.mqtt.slug = slug;
                            c.mqtt.manufacturer = parts.next().unwrap_or_default();
                            c.mqtt.model = parts.next().unwrap_or_default();
                        }
                    }
                    "audio" => c.audio = crate::audio::Setup::parse(v),
                    "rotate" => {
                        c.rotate = match v {
                            "90" => 90,
                            "180" => 180,
                            "270" => 270,
                            _ => 0,
                        }
                    }
                    "scale" => c.scale = v.parse().ok().filter(|s| (0.5..=4.0).contains(s)).unwrap_or(0.0),
                    "touch_map" => c.touch_map = v.to_lowercase(),
                    "power_invert" => c.power_invert = matches!(v, "1" | "yes" | "true"),
                    "power_off" => c.power_off = matches!(v, "1" | "yes" | "true"),
                    "dim_after" => c.dim_after = v.parse().unwrap_or(0),
                    "dim_level" => c.dim_level = v.parse().unwrap_or(40).clamp(1, 255),
                    _ => eprintln!("f800-ha: unknown key {k} in {path}"),
                }
            }
        }
        c
    }

    /// all entity ids the panel subscribes to
    pub fn entity_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.climates.iter().chain(&self.lights).map(|e| e.id.clone()).collect();
        if !self.weather.is_empty() {
            ids.push(self.weather.clone());
        }
        if let Some((e, status)) = &self.action {
            ids.push(e.id.clone());
            ids.extend(status.clone());
        }
        ids.sort();
        ids.dedup();
        ids
    }
}
