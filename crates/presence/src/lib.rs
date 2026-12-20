//! One owner for a user's activity. The game never opens a second Discord connection.
mod ipc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::watch;
use tokio::time::{Duration, Instant, sleep_until};

pub const PLAY_URL: &str = "https://grailwar.ru";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub application_id: String,
    pub large_image: String,
    pub small_image: Option<String>,
    pub interval_secs: u64,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            application_id: String::new(),
            large_image: "grailwar".into(),
            small_image: None,
            interval_secs: 45,
        }
    }
}
impl Config {
    pub fn valid(&self) -> bool {
        let valid_key = |s: &str| {
            (2..=128).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        };
        (17..=20).contains(&self.application_id.len())
            && self.application_id.bytes().all(|b| b.is_ascii_digit())
            && !self.application_id.starts_with('0')
            && self.application_id.parse::<u64>().is_ok()
            && valid_key(&self.large_image)
            && self.small_image.as_deref().is_none_or(valid_key)
    }
    pub fn interval(&self) -> Duration {
        Duration::from_secs(self.interval_secs.clamp(20, 300))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    #[default]
    Launcher,
    Updating,
    Connecting,
    Playing {
        started: u64,
    },
}
impl State {
    pub fn label(self) -> &'static str {
        match self {
            Self::Launcher => "В лаунчере",
            Self::Updating => "Обновляет клиент",
            Self::Connecting => "Подключается к серверу",
            Self::Playing { .. } => "На сервере GrailWar",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Online {
    players: u16,
    capacity: u16,
    until: Instant,
}
impl Online {
    /// 'age' is computed by the control plane from a signed game-server heartbeat.
    pub fn new(players: u16, capacity: u16, age: u64) -> Option<Self> {
        if capacity == 0 || capacity > 1024 || players > capacity || age >= 60 {
            return None;
        }
        Some(Self {
            players,
            capacity,
            until: Instant::now() + Duration::from_secs(60 - age),
        })
    }
    pub fn expires(self) -> Instant {
        self.until
    }
    pub fn numbers(self) -> Option<(u16, u16)> {
        (Instant::now() < self.until).then_some((self.players, self.capacity))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct View {
    pub enabled: bool,
    pub config: Config,
    pub state: State,
    pub online: Option<Online>,
}

impl View {
    fn active(&self) -> bool {
        self.enabled && self.config.valid()
    }
    fn activity(&self) -> Value {
        let mut data = json!({"type":0,"details":self.state.label(),
            "assets":{"large_image":self.config.large_image,"large_text":"GrailWar"},
            "buttons":[{"label":"Играть","url":PLAY_URL}]});
        if let Some(key) = &self.config.small_image {
            data["assets"]["small_image"] = json!(key);
        }
        if let Some((n, m)) = self.online.and_then(Online::numbers) {
            data["state"] = json!(format!("[{n}/{m}] игроков онлайн"));
        }
        if let State::Playing { started } = self.state {
            data["timestamps"] = json!({"start":started});
        }
        data
    }
}
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Disabled,
    Unconfigured,
    Searching,
    Connected,
    Rejected,
}

/// Dropping all senders or disabling in settings clears the activity and closes IPC.
pub async fn run(rx: watch::Receiver<View>, status: watch::Sender<Status>) {
    run_with(rx, status, ipc::connect).await
}
async fn run_with<F, S>(
    mut rx: watch::Receiver<View>,
    status: watch::Sender<Status>,
    connect: impl Fn() -> F,
) where
    F: std::future::Future<Output = Option<S>>,
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let mut delay = 2;
    loop {
        let current = rx.borrow_and_update().clone();
        if !current.active() {
            status.send_replace(if current.enabled {
                Status::Unconfigured
            } else {
                Status::Disabled
            });
            if rx.changed().await.is_err() {
                return;
            }
            delay = 2;
            continue;
        }
        status.send_replace(Status::Searching);
        if let Some(stream) = connect().await {
            let exit = ipc::serve(stream, &mut rx, &status, &current.config.application_id).await;
            if exit.is_ok() {
                delay = 2;
                if rx.has_changed().is_err() {
                    return;
                }
                continue;
            }
            if *status.borrow() == Status::Connected {
                delay = 2
            }
            if *status.borrow() != Status::Rejected {
                status.send_replace(Status::Searching);
            }
        }
        let deadline = Instant::now() + Duration::from_secs(delay);
        delay = (delay * 2).min(60);
        loop {
            tokio::select! {
                _=sleep_until(deadline)=>break,
                result=rx.changed()=>{
                    if result.is_err(){return}
                    let v=rx.borrow_and_update();
                    if !v.active()||v.config.application_id!=current.config.application_id {delay=2;break}
                }
            }
        }
    }
}
