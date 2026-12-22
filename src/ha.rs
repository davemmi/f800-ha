//! Home Assistant WebSocket client (plain ws:// on the local network).
//! Keeps the states of the subscribed entities and the daily forecast, sends
//! service calls, reconnects on any error.

use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use tungstenite::{Message, WebSocket};

#[derive(Clone, Debug, Default)]
pub struct EntityState {
    pub state: String,
    pub attrs: Map<String, Value>,
}

pub enum Event {
    Response { tag: String, value: Value },
    Status { ok: bool, text: String },
    States(HashMap<String, EntityState>),
    Forecast(Vec<Value>),
}

#[derive(Default)]
pub struct Call {
    pub domain: &'static str,
    pub service: &'static str,
    /// one entity id, or several separated by commas
    pub entity: String,
    pub data: Value,
    /// ask for the service response; it comes back as Event::Response with this tag
    pub response: Option<String>,
}

const SUB_ENTITIES: u64 = 1;
const SUB_FORECAST: u64 = 2;

pub fn run<T>(
    url: String,
    token: String,
    entities: Vec<String>,
    weather: String,
    tx: Sender<T>,
    wrap: fn(Event) -> T,
    calls: Receiver<Call>,
) {
    let send = |e: Event| tx.send(wrap(e)).is_ok();
    if token.is_empty() {
        send(Event::Status { ok: false, text: "kein Token in /data/f800-ha.conf".into() });
        return;
    }
    let mut backoff = 2;
    let mut held: Vec<(Instant, Call)> = Vec::new();
    loop {
        let started = Instant::now();
        let err = session(&url, &token, &entities, &weather, &send, &calls, &mut held);
        if !send(Event::Status { ok: false, text: err.clone() }) {
            return;
        }
        eprintln!("f800-ha: HA: {err}");
        if err.contains("Token") {
            backoff = 60;
        } else if started.elapsed() > Duration::from_secs(60) {
            backoff = 2;
        }
        // calls made while offline: keep only the last 10 s (sent after the
        // reconnect), older ones would fire much later than the tap
        let until = Instant::now() + Duration::from_secs(backoff);
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            match calls.recv_timeout(left) {
                Ok(c) => held.push((Instant::now(), c)),
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        held.retain(|(t, _)| t.elapsed() < Duration::from_secs(10));
        backoff = (backoff * 2).min(30);
    }
}

fn host_port(url: &str) -> Option<String> {
    let rest = url.strip_prefix("ws://")?;
    let hp = rest.split('/').next()?;
    Some(if hp.contains(':') { hp.to_string() } else { format!("{hp}:80") })
}

fn read_json(ws: &mut WebSocket<TcpStream>) -> Result<Option<Value>, String> {
    match ws.read() {
        Ok(Message::Text(t)) => serde_json::from_str(t.as_str()).map(Some).map_err(|e| e.to_string()),
        Ok(Message::Close(_)) => Err("Verbindung geschlossen".into()),
        Ok(_) => Ok(None),
        // a timeout, or a signal interrupting the read (EINTR): nothing yet, try again
        Err(tungstenite::Error::Io(e))
            if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) =>
        {
            Ok(None)
        }
        Err(e) => Err(e.to_string()),
    }
}

fn write_json(ws: &mut WebSocket<TcpStream>, v: Value) -> Result<(), String> {
    let mut r = ws.send(Message::text(v.to_string()));
    // interrupted by a signal: the frame is queued, flush it again
    for _ in 0..20 {
        match &r {
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::Interrupted | ErrorKind::WouldBlock) => {
                r = ws.flush();
            }
            _ => break,
        }
    }
    r.map_err(|e| e.to_string())
}

fn session(
    url: &str,
    token: &str,
    entities: &[String],
    weather: &str,
    send: &dyn Fn(Event) -> bool,
    calls: &Receiver<Call>,
    held: &mut Vec<(Instant, Call)>,
) -> String {
    let Some(hp) = host_port(url) else { return format!("ungültige ha_url {url}") };
    let addr = match hp.to_socket_addrs().ok().and_then(|mut a| a.next()) {
        Some(a) => a,
        None => return format!("{hp} nicht auflösbar"),
    };
    // connect and handshake; a signal (a helper program ending) can cut a
    // blocking call short, which is no reason to give up
    let mut attempt = 0;
    let mut ws = loop {
        attempt += 1;
        let stream = match TcpStream::connect_timeout(&addr, Duration::from_secs(5)) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted && attempt < 4 => continue,
            Err(e) => return format!("{hp}: {e}"),
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let _ = stream.set_nodelay(true);
        match tungstenite::client(url, stream) {
            Ok((ws, _)) => break ws,
            Err(tungstenite::HandshakeError::Failure(tungstenite::Error::Io(e)))
                if e.kind() == std::io::ErrorKind::Interrupted && attempt < 4 =>
            {
                continue
            }
            Err(e) => return format!("Handshake: {e}"),
        }
    };

    // auth
    let auth_start = Instant::now();
    loop {
        let msg = match read_json(&mut ws) {
            Ok(Some(m)) => m,
            // nothing yet (or a signal cut the wait short): wait on, up to 10 s
            Ok(None) if auth_start.elapsed() < Duration::from_secs(10) => continue,
            Ok(None) => return "keine Antwort".into(),
            Err(e) => return e,
        };
        match msg["type"].as_str() {
            Some("auth_required") => {
                if let Err(e) = write_json(&mut ws, json!({"type": "auth", "access_token": token})) {
                    return e;
                }
            }
            Some("auth_ok") => break,
            Some("auth_invalid") => return "Token ungültig".into(),
            _ => {}
        }
    }
    let ok = write_json(&mut ws, json!({"id": SUB_ENTITIES, "type": "subscribe_entities", "entity_ids": entities}))
        .and_then(|_| {
            if weather.is_empty() {
                return Ok(());
            }
            write_json(
                &mut ws,
                json!({"id": SUB_FORECAST, "type": "weather/subscribe_forecast",
                       "entity_id": weather, "forecast_type": "hourly"}),
            )
        });
    if let Err(e) = ok {
        return e;
    }
    let _ = ws.get_mut().set_read_timeout(Some(Duration::from_millis(100)));
    if !send(Event::Status { ok: true, text: "verbunden".into() }) {
        return "beendet".into();
    }

    let mut states: HashMap<String, EntityState> = HashMap::new();
    let mut next_id = 10u64;
    let mut waiting: HashMap<u64, String> = HashMap::new();
    let mut last_rx = Instant::now();
    let mut ping_sent: Option<Instant> = None;
    loop {
        // incoming
        loop {
            let msg = match read_json(&mut ws) {
                Ok(Some(m)) => m,
                Ok(None) => break,
                Err(e) => return e,
            };
            last_rx = Instant::now();
            match (msg["type"].as_str(), msg["id"].as_u64()) {
                (Some("event"), Some(SUB_ENTITIES)) => {
                    apply_entities(&mut states, &msg["event"]);
                    if !send(Event::States(states.clone())) {
                        return "beendet".into();
                    }
                }
                (Some("event"), Some(SUB_FORECAST)) => {
                    if let Some(list) = msg["event"]["forecast"].as_array() {
                        send(Event::Forecast(list.clone()));
                    }
                }
                (Some("pong"), _) => ping_sent = None,
                (Some("result"), Some(id)) if msg["success"] == true && waiting.contains_key(&id) => {
                    let tag = waiting.remove(&id).unwrap();
                    send(Event::Response { tag, value: msg["result"]["response"].clone() });
                }
                (Some("result"), _) if msg["success"] == false => {
                    eprintln!("f800-ha: HA error: {}", msg["error"]);
                    let text = msg["error"]["message"].as_str().unwrap_or("Fehler").to_string();
                    send(Event::Status { ok: true, text: format!("verbunden – {text}") });
                }
                _ => {}
            }
        }
        // outgoing: taps from a short outage first, then new ones
        loop {
            let next = if !held.is_empty() {
                let (t, c) = held.remove(0);
                if t.elapsed() > Duration::from_secs(10) {
                    continue;
                }
                Ok(c)
            } else {
                calls.try_recv()
            };
            match next {
                Ok(c) => {
                    next_id += 1;
                    let mut v = json!({"id": next_id, "type": "call_service", "domain": c.domain,
                                   "service": c.service, "service_data": c.data,
                                   "target": {"entity_id": c.entity}});
                    if let Some(tag) = c.response.clone() {
                        v["return_response"] = json!(true);
                        waiting.insert(next_id, tag);
                    }
                    eprintln!("f800-ha: call {}.{} {}", c.domain, c.service, c.entity);
                    if let Err(e) = write_json(&mut ws, v) {
                        return e;
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(_) => return "beendet".into(),
            }
        }
        // keep-alive
        if let Some(t) = ping_sent {
            if t.elapsed() > Duration::from_secs(15) {
                return "keine Antwort auf ping".into();
            }
        } else if last_rx.elapsed() > Duration::from_secs(30) {
            next_id += 1;
            if let Err(e) = write_json(&mut ws, json!({"id": next_id, "type": "ping"})) {
                return e;
            }
            ping_sent = Some(Instant::now());
            last_rx = Instant::now();
        }
        let _ = ws.flush();
    }
}

/// subscribe_entities event: "a" = added (full), "c" = changed ("+" merge,
/// "-" removed attribute keys), "r" = removed
fn apply_entities(states: &mut HashMap<String, EntityState>, ev: &Value) {
    if let Some(a) = ev["a"].as_object() {
        for (id, v) in a {
            states.insert(
                id.clone(),
                EntityState {
                    state: v["s"].as_str().unwrap_or("").to_string(),
                    attrs: v["a"].as_object().cloned().unwrap_or_default(),
                },
            );
        }
    }
    if let Some(c) = ev["c"].as_object() {
        for (id, v) in c {
            let e = states.entry(id.clone()).or_default();
            if let Some(plus) = v.get("+") {
                if let Some(s) = plus["s"].as_str() {
                    e.state = s.to_string();
                }
                if let Some(attrs) = plus["a"].as_object() {
                    for (k, val) in attrs {
                        e.attrs.insert(k.clone(), val.clone());
                    }
                }
            }
            if let Some(keys) = v.get("-").and_then(|m| m["a"].as_array()) {
                for k in keys.iter().filter_map(|k| k.as_str()) {
                    e.attrs.remove(k);
                }
            }
        }
    }
    if let Some(r) = ev["r"].as_array() {
        for id in r.iter().filter_map(|i| i.as_str()) {
            states.remove(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compressed_states() {
        let mut s = HashMap::new();
        apply_entities(&mut s, &json!({"a": {"light.x": {"s": "on", "a": {"brightness": 100, "friendly_name": "X"}}}}));
        apply_entities(&mut s, &json!({"c": {"light.x": {"+": {"s": "off"}, "-": {"a": ["brightness"]}}}}));
        assert_eq!(s["light.x"].state, "off");
        assert!(s["light.x"].attrs.get("brightness").is_none());
        apply_entities(&mut s, &json!({"c": {"light.x": {"+": {"s": "on", "a": {"brightness": 50}}}}}));
        assert_eq!(s["light.x"].attrs["brightness"], 50);
        assert_eq!(s["light.x"].attrs["friendly_name"], "X");
    }
}
