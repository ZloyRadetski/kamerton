//! Поддельный Soloist: тот же тестовый файл, запущенный по ссылке с именем `soloist`.
//!
//! Управляется файлами рядом со ссылкой: `expired`, `crash`, `drop`, `pair-now`.
//! Всё полученное пишет в `log`, свои pid — в `pids`.
//! Длина трека — цифры в конце его идентификатора, в миллисекундах.

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

fn append(path: &Path, line: &str) {
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
    writeln!(file, "{line}").unwrap();
}

fn option(args: &[String], name: &str) -> PathBuf {
    args[args.iter().position(|a| a == name).unwrap() + 1].clone().into()
}

pub fn run(args: &[String]) -> ! {
    let home = PathBuf::from(&args[0]).parent().unwrap().to_owned();
    append(&home.join("log"), &format!("args {}", args[1..].join(" ")));
    if home.join("expired").exists() {
        std::process::exit(10);
    }
    match args[1].as_str() {
        "--version" => println!("Spotify Soloist 1.0.0 (built 2099-01-01) linux x86_64"),
        "setup-api-key" => {
            let mut key = String::new();
            std::io::stdin().read_line(&mut key).unwrap();
            std::fs::write(option(args, "--data-dir").join("key"), key.trim_end()).unwrap();
        }
        _ => {
            let data = option(args, "--data-dir");
            if args.iter().any(|a| a == "--pair") {
                if !data.join("key").exists() {
                    std::process::exit(1);
                }
                while !home.join("pair-now").exists() {
                    std::thread::sleep(Duration::from_millis(20));
                }
                std::fs::write(data.join("session"), "paired").unwrap();
            } else {
                append(&home.join("pids"), &std::process::id().to_string());
                tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(serve(home, data));
            }
        }
    }
    std::process::exit(0);
}

#[derive(Default)]
struct Deck {
    current: Option<String>,
    queue: Vec<String>,
    playing: bool,
    position: u64,
    since: Option<Instant>,
    active: bool,
}

fn duration(uri: &str) -> u64 {
    let digits = uri.len() - uri.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    uri[uri.len() - digits..].parse().unwrap_or(7000)
}

fn entity(uri: &str) -> Value {
    json!({"uri": uri, "entity_type": "track", "decorations": {
        "identity": {"name": format!("Song {}", uri.rsplit(':').next().unwrap())},
        "playback": {"duration_ms": duration(uri)}}})
}

impl Deck {
    fn now(&self) -> u64 {
        self.position + self.since.filter(|_| self.playing).map_or(0, |s| s.elapsed().as_millis() as u64)
    }
    fn set(&mut self, position: u64, playing: bool) {
        self.position = position;
        self.playing = playing;
        self.since = Some(Instant::now());
    }
    fn position(&self) -> Value {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
        json!({"position_ms": self.now(), "timestamp_ms": stamp, "speed": if self.playing { 1.0 } else { 0.0 }})
    }
    fn status(&self) -> Value {
        json!({"type": "playback_changed", "status": if self.playing { "playing" } else { "paused" }})
    }
    fn snapshot(&self) -> Value {
        json!({"type": "playback_state", "status": if self.playing { "playing" } else { "paused" },
            "item": self.current.as_deref().map(entity), "position": self.position(), "is_active": self.active})
    }
    fn queue(&self) -> Value {
        let upcoming: Vec<_> = self.queue.iter().map(|u| json!({"uid": u, "source": "queue", "item": entity(u)})).collect();
        json!({"type": "queue_changed", "previous": [], "upcoming": upcoming})
    }
    fn start(&mut self, uri: String) -> Vec<Value> {
        self.current = Some(uri.clone());
        self.set(0, true);
        vec![self.queue(), json!({"type": "track_changed", "item": entity(&uri)}), self.status(), self.snapshot()]
    }
    fn advance(&mut self) -> Option<Vec<Value>> {
        (!self.queue.is_empty()).then(|| {
            let next = self.queue.remove(0);
            self.start(next)
        })
    }

    fn command(&mut self, message: &Value) -> Vec<Value> {
        let name = message["command"].as_str().unwrap();
        let accepted = json!({"type": "command_result", "command": name});
        let mut out = vec![accepted];
        match name {
            "play" => match message["uri"].as_str() {
                Some(uri) if uri.contains("bad") => {
                    return vec![json!({"type": "error", "message": "cannot play"})];
                }
                Some(uri) => out.extend(self.start(uri.into())),
                None => {
                    self.set(self.now(), true);
                    out.push(self.status());
                }
            },
            "pause" => {
                self.set(self.now(), false);
                out.push(self.status());
            }
            "seek" => {
                self.set(message["position_ms"].as_u64().unwrap(), self.playing);
                // Ответ на `seek` приходит, когда плеер уже перемотал.
                out.insert(0, json!({"type": "position_sync", "position": self.position()}));
            }
            "skip_next" => out.extend(self.advance().unwrap_or_default()),
            "add_to_queue" => {
                self.queue.push(message["uri"].as_str().unwrap().into());
                out.push(self.queue());
            }
            "activate" | "deactivate" => {
                self.active = name == "activate";
                out.push(json!({"type": "device_changed", "is_active": self.active, "device_name": "Kamerton"}));
            }
            _ => {}
        }
        out
    }

    /// Конец трека: очередь или остановка.
    fn finished(&mut self) -> Vec<Value> {
        if !self.playing || self.current.as_deref().is_none_or(|u| self.now() < duration(u)) {
            return Vec::new();
        }
        self.advance().unwrap_or_else(|| {
            self.set(duration(self.current.as_deref().unwrap()), false);
            vec![self.status()]
        })
    }
}

async fn serve(home: PathBuf, data: PathBuf) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    std::fs::write(data.join("ws.addr"), "127.0.0.1").unwrap();
    std::fs::write(data.join("ws.port"), listener.local_addr().unwrap().port().to_string()).unwrap();
    let mut deck = Deck::default();
    let mut tick = tokio::time::interval(Duration::from_millis(20));
    loop {
        let (stream, _) = listener.accept().await.unwrap();
        stream.set_nodelay(true).unwrap();
        let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await else {
            continue;
        };
        let logged_in = data.join("session").exists();
        // Сначала «ещё не вошёл»: сессия восстанавливается не сразу.
        let active = deck.active;
        let auth = |logged_in| json!({"type": "auth_state", "logged_in": logged_in, "is_active": active, "device_name": "Kamerton"});
        let mut out = vec![auth(false)];
        if logged_in {
            out.push(auth(true));
            out.push(deck.snapshot());
        }
        loop {
            let mut broken = false;
            for message in out.drain(..) {
                broken |= socket.send(Message::text(message.to_string())).await.is_err();
            }
            if broken {
                break;
            }
            tokio::select! {
                frame = socket.next() => match frame {
                    Some(Ok(Message::Text(text))) => {
                        let message: Value = serde_json::from_str(&text).unwrap();
                        assert_eq!(message["type"], "command");
                        let argument = ["uri", "position_ms", "volume"].iter().find_map(|k| message.get(k));
                        let argument = argument.map(|v| v.to_string().replace('"', "")).unwrap_or_default();
                        append(&home.join("log"), format!("{} {argument}", message["command"].as_str().unwrap()).trim_end());
                        out = deck.command(&message);
                    }
                    Some(Ok(_)) => {}
                    _ => break,
                },
                _ = tick.tick() => {
                    if std::fs::remove_file(home.join("crash")).is_ok() {
                        std::process::exit(1);
                    }
                    if std::fs::remove_file(home.join("drop")).is_ok() {
                        break;
                    }
                    out = deck.finished();
                }
            }
        }
    }
}
