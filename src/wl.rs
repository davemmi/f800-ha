//! Wiener Linien real-time departures (open government data monitor API).

use serde_json::Value;
use std::sync::mpsc::Sender;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct Line {
    pub stop: String,
    pub line: String,
    pub tram: bool,
    pub towards: String,
    pub countdowns: Vec<i64>,
}

pub enum Event {
    Departures(Vec<Line>),
    Error(String),
}

const URL: &str = "https://www.wienerlinien.at/ogd_realtime/monitor";

pub fn run<T>(stops: Vec<u32>, interval: u64, tx: Sender<T>, wrap: fn(Event) -> T) {
    if stops.is_empty() {
        return;
    }
    #[allow(deprecated)] // ring has no post-quantum key exchange; fine for this API
    let _ = rustls::crypto::ring::default_provider().install_default();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(15)))
        .user_agent("f800-ha")
        .build()
        .into();
    let query: String = stops.iter().map(|s| format!("stopId={s}")).collect::<Vec<_>>().join("&");
    let url = format!("{URL}?{query}");
    loop {
        // TLS needs the right time: wait for NTP after a cold boot
        let ev = if !crate::clock::is_set(crate::clock::unix_now()) {
            Event::Error("warte auf Uhrzeit (NTP)".into())
        } else {
            match fetch(&agent, &url, &stops) {
                Ok(lines) => Event::Departures(lines),
                Err(e) => {
                    eprintln!("f800-ha: Wiener Linien: {e}");
                    Event::Error(e)
                }
            }
        };
        let retry_soon = matches!(ev, Event::Error(_));
        if tx.send(wrap(ev)).is_err() {
            return;
        }
        std::thread::sleep(Duration::from_secs(if retry_soon { 10 } else { interval }));
    }
}

fn fetch(agent: &ureq::Agent, url: &str, order: &[u32]) -> Result<Vec<Line>, String> {
    let body = agent
        .get(url)
        .call()
        .map_err(|e| e.to_string())?
        .body_mut()
        .read_to_string()
        .map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    Ok(parse(&v, order))
}

/// One entry per (stop, line, direction), in the order of the configured stop ids.
pub fn parse(v: &Value, order: &[u32]) -> Vec<Line> {
    let mut out: Vec<(usize, Line)> = Vec::new();
    for m in v["data"]["monitors"].as_array().into_iter().flatten() {
        let props = &m["locationStop"]["properties"];
        let stop = props["title"].as_str().unwrap_or("").to_string();
        let rbl = props["attributes"]["rbl"].as_u64().unwrap_or(0) as u32;
        let pos = order.iter().position(|&s| s == rbl).unwrap_or(usize::MAX);
        for l in m["lines"].as_array().into_iter().flatten() {
            let countdowns: Vec<i64> = l["departures"]["departure"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|d| d["departureTime"]["countdown"].as_i64())
                .take(3)
                .collect();
            out.push((
                pos,
                Line {
                    stop: stop.clone(),
                    line: l["name"].as_str().unwrap_or("?").to_string(),
                    tram: l["type"].as_str() == Some("ptTram"),
                    towards: tidy(l["towards"].as_str().unwrap_or("")),
                    countdowns,
                },
            ));
        }
    }
    out.sort_by_key(|(p, _)| *p);
    out.into_iter().map(|(_, l)| l).collect()
}

/// "KARLSPLATZ U" -> "Karlsplatz U"; mixed case stays as it is
fn tidy(s: &str) -> String {
    let s = s.trim();
    if s.chars().any(|c| c.is_lowercase()) {
        return s.to_string();
    }
    s.split(' ')
        .map(|w| {
            if w.chars().count() <= 2 {
                return w.to_string();
            }
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_string() + &c.as_str().to_lowercase(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
