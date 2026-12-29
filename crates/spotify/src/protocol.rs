//! Сообщения локального WebSocket Soloist. Разбор терпимый: незнакомое пропускаем.

use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Status {
    #[default]
    Idle,
    Playing,
    Paused,
    Buffering,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Item {
    pub uri: String,
    pub name: String,
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Position {
    pub position_ms: u64,
    pub timestamp_ms: Option<u64>,
    pub speed: f64,
}

#[derive(Debug, Default)]
pub struct Snapshot {
    pub status: Option<Status>,
    pub item: Option<Item>,
    pub position: Option<Position>,
    pub active: Option<bool>,
}

#[derive(Debug)]
pub enum Incoming {
    Auth {
        logged_in: bool,
        active: Option<bool>,
    },
    /// `playback_state` и все частичные события.
    State(Snapshot),
    /// Ручная очередь и треки автопродолжения, которые подобрал сам Soloist.
    Queue {
        manual: Vec<String>,
        autoplay: Vec<String>,
    },
    Accepted(String),
    Error(String),
}

fn status(value: &Value) -> Option<Status> {
    Some(match value.as_str()? {
        "idle" => Status::Idle,
        "playing" => Status::Playing,
        "paused" => Status::Paused,
        "buffering" => Status::Buffering,
        _ => return None,
    })
}

fn item(value: &Value) -> Option<Item> {
    let uri = value["uri"].as_str().filter(|u| !u.is_empty())?;
    let decorations = &value["decorations"];
    Some(Item {
        uri: uri.into(),
        name: decorations["identity"]["name"].as_str().unwrap_or_default().into(),
        duration_ms: decorations["playback"]["duration_ms"].as_f64().filter(|d| *d > 0.0).map(|d| d as u64),
    })
}

fn position(value: &Value) -> Option<Position> {
    let position_ms = value["position_ms"].as_f64()?.max(0.0) as u64;
    Some(Position {
        position_ms,
        timestamp_ms: value["timestamp_ms"].as_f64().map(|t| t as u64),
        speed: value["speed"].as_f64().filter(|s| s.is_finite() && *s >= 0.0).unwrap_or(1.0),
    })
}

pub fn parse(text: &str) -> Option<Incoming> {
    let v: Value = serde_json::from_str(text).ok()?;
    Some(match v["type"].as_str()? {
        "auth_state" => Incoming::Auth { logged_in: v["logged_in"].as_bool()?, active: v["is_active"].as_bool() },
        "playback_state" => Incoming::State(Snapshot {
            status: status(&v["status"]),
            item: item(&v["item"]),
            position: position(&v["position"]),
            active: v["is_active"].as_bool(),
        }),
        "track_changed" => Incoming::State(Snapshot { item: item(&v["item"]), ..Default::default() }),
        "playback_changed" => Incoming::State(Snapshot { status: status(&v["status"]), ..Default::default() }),
        "position_sync" => Incoming::State(Snapshot { position: position(&v["position"]), ..Default::default() }),
        "device_changed" => Incoming::State(Snapshot { active: v["is_active"].as_bool(), ..Default::default() }),
        "queue_changed" => {
            let upcoming = v["upcoming"].as_array()?;
            let pick = |source: &str| {
                upcoming
                    .iter()
                    .filter(|e| e["source"] == source)
                    .filter_map(|e| e["item"]["uri"].as_str().map(str::to_owned))
                    .collect()
            };
            Incoming::Queue { manual: pick("queue"), autoplay: pick("autoplay") }
        }
        "command_result" => Incoming::Accepted(v["command"].as_str()?.into()),
        "error" => Incoming::Error(v["message"].as_str().unwrap_or_default().into()),
        _ => return None,
    })
}

/// Команда Soloist: имя и готовый JSON.
pub fn command(name: &'static str, mut fields: Value) -> (&'static str, String) {
    if !fields.is_object() {
        fields = json!({});
    }
    fields["type"] = json!("command");
    fields["command"] = json!(name);
    (name, fields.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_changed_separates_manual_and_autoplay() {
        let msg = json!({
            "type": "queue_changed",
            "upcoming": [
                {"source": "queue", "item": {"uri": "spotify:track:m1"}},
                {"source": "context", "item": {"uri": "spotify:track:c1"}},
                {"source": "autoplay", "item": {"uri": "spotify:track:a1"}},
                {"source": "autoplay", "item": {"uri": "spotify:track:a2"}}
            ]
        })
        .to_string();
        match parse(&msg) {
            Some(Incoming::Queue { manual, autoplay }) => {
                assert_eq!(manual, ["spotify:track:m1"]);
                assert_eq!(autoplay, ["spotify:track:a1", "spotify:track:a2"]);
            }
            other => panic!("ждали Queue, получили {other:?}"),
        }
    }
}
