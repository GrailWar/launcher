//! Session ownership is independent from Discord availability. The launcher owns the RPC pipe.
//! The Runtime can only mark a world as ready for this randomly addressed launch.
use crate::{
    api::{Api, Launch, Server},
    identity::random_id,
    install::Installed,
    standby::Menu,
    steam::{self, Game},
};
use anyhow::{Context, Result, bail, ensure};
use gw_presence::{State, View};
use gw_session::{TICKET, Ticket, now, seal};
use std::path::Path;
use tokio::io::AsyncWriteExt;
use tokio::{
    io::AsyncReadExt,
    sync::watch,
    time::{Duration, Instant, sleep, timeout},
};
use tokio_util::sync::CancellationToken;

pub struct MapLoad {
    phase: parking_lot::Mutex<&'static str>,
    enter: tokio::sync::Notify,
    changed: Box<dyn Fn(&'static str) + Send + Sync>,
}
impl MapLoad {
    pub fn new(changed: impl Fn(&'static str) + Send + Sync + 'static) -> Self {
        Self {
            phase: parking_lot::Mutex::new("loading"),
            enter: tokio::sync::Notify::new(),
            changed: Box::new(changed),
        }
    }
    pub fn phase(&self) -> &'static str {
        *self.phase.lock()
    }
    fn loaded(&self) -> Result<()> {
        let mut phase = self.phase.lock();
        ensure!(*phase == "loading", "Повторный сигнал карты.");
        *phase = "ready";
        drop(phase);
        (self.changed)("ready");
        Ok(())
    }
    pub fn request(&self) -> Result<()> {
        let mut phase = self.phase.lock();
        if *phase == "entering" {
            return Ok(());
        }
        ensure!(*phase == "ready", "Карта ещё загружается.");
        *phase = "entering";
        drop(phase);
        (self.changed)("entering");
        self.enter.notify_one();
        Ok(())
    }
}

#[derive(Default)]
struct Admission {
    runtime: bool,
    world: bool,
    server: u64,
}
impl Admission {
    fn byte(&mut self, code: u8) -> Result<bool> {
        match code {
            b'R' if !self.runtime => self.runtime = true,
            b'W' if self.runtime && !self.world => self.world = true,
            b'X' => return Ok(false),
            _ => bail!("Недопустимый сигнал Runtime."),
        }
        Ok(true)
    }
    fn state(&self) -> State {
        if self.runtime && self.world && self.server > 0 {
            State::Playing {
                started: self.server,
            }
        } else {
            State::Connecting
        }
    }
    fn closed(&self) -> Result<()> {
        ensure!(
            matches!(self.state(), State::Playing { .. }),
            "Игра закрылась до входа на сервер."
        );
        Ok(())
    }
}
pub struct GameSession<'a> {
    pub api: &'a Api,
    pub game: &'a Game,
    pub server: &'a Server,
    pub installed: &'a Installed,
    pub root: &'a Path,
    pub device: &'a str,
    pub cache_mib: usize,
    pub presence: watch::Sender<View>,
    pub cancel: CancellationToken,
    pub world_ready: Option<&'a (dyn Fn() + Sync)>,
}
impl GameSession<'_> {
    pub async fn run(&self) -> Result<()> {
        self.run_mode(None, None, |_| {}).await
    }
    pub async fn preload(
        &self,
        stage: &MapLoad,
        menu: Option<&Menu>,
        sent: impl FnOnce(std::net::SocketAddr),
    ) -> Result<()> {
        ensure!(
            self.installed
                .manifest
                .resolved()
                .keys()
                .any(|p| p.starts_with("maps/") && p.ends_with(".bsp")),
            "В подписанном GWP нет карты maps/*.bsp. Доступен обычный вход."
        );
        self.run_mode(Some(stage), menu, sent).await
    }
    pub async fn run_prepared(
        &self,
        menu: &Menu,
        sent: impl FnOnce(std::net::SocketAddr),
    ) -> Result<()> {
        self.run_mode(None, Some(menu), sent).await
    }
    async fn run_mode(
        &self,
        stage: Option<&MapLoad>,
        menu: Option<&Menu>,
        sent: impl FnOnce(std::net::SocketAddr),
    ) -> Result<()> {
        ensure!(!self.cancel.is_cancelled(), "Запуск отменён.");
        if let Some(open) = menu {
            open.validate(self.game, self.api, self.server, self.installed.project())?;
            ensure!(
                open.manifest() == self.installed.envelope_id,
                "Изменился выпуск клиента."
            );
        }
        let addresses = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => bail!("Запуск отменён."),
            result = steam::resolve(&self.server.address) => result?,
        };
        // Once the request has been sent, keep its ID so that even a
        // cancellation during admission can revoke the newly issued ticket.
        ensure!(!self.cancel.is_cancelled(), "Запуск отменён.");
        let launch = self
            .api
            .begin(self.server, self.device, self.installed, &self.game.build)
            .await?;
        let id = launch.id.clone();
        let cancelled = self.cancel.clone();
        self.presence.send_modify(|p| p.state = State::Connecting);
        let result = tokio::select! {
            biased;
            _=cancelled.cancelled()=>Ok(()),
            r=self.bridge(launch,addresses,stage,menu,sent)=>r
        };
        self.presence.send_modify(|p| p.state = State::Launcher);
        let _ = tokio::fs::remove_file(self.root.join(TICKET)).await;
        let _ = self.api.end_project(self.installed.project(), &id).await;
        result
    }
    #[cfg(windows)]
    async fn bridge(
        &self,
        mut launch: Launch,
        addresses: Vec<std::net::SocketAddr>,
        stage: Option<&MapLoad>,
        menu: Option<&Menu>,
        sent: impl FnOnce(std::net::SocketAddr),
    ) -> Result<()> {
        use tokio::net::windows::named_pipe::ServerOptions;
        let ticket = Ticket {
            modules: self.installed.selection.modules.clone(),
            preload_map: stage.is_some(),
            id: std::mem::take(&mut launch.id),
            ticket: std::mem::take(&mut launch.ticket),
            expires: launch.expires,
            keys: launch.keys.take().unwrap_or_default(),
            channel: self.server.channel.clone(),
            server: self.server.id.clone(),
            generation: self.installed.manifest.generation,
            addresses: addresses.iter().map(|a| a.to_string()).collect(),
            pipe: random_id(),
            cache_mib: self.cache_mib,
            manifest: self.installed.envelope_id.clone(),
        };
        ticket.validate()?;
        let mut pipe = ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .access_outbound(stage.is_some())
            .max_instances(1)
            .create(ticket.pipe_name())?;
        // Current bridge acknowledges the push before /session returns. When
        // the connection was interrupted the signed periodic snapshot takes over.
        if !launch.ready {
            timeout(Duration::from_secs(52), async {
                let mut delay = Duration::from_millis(300);
                loop {
                    let h = self
                        .api
                        .project_heartbeat(self.installed.project(), &ticket.id)
                        .await?;
                    if h.ready {
                        break;
                    }
                    sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_secs(3));
                }
                Ok::<_, anyhow::Error>(())
            })
            .await
            .context("Игровой сервер не получил допуск.")??;
        }
        ensure!(!self.cancel.is_cancelled(), "Запуск отменён.");
        ticket.validate()?;
        seal(&self.root.join(TICKET), &ticket)?;
        let id = ticket.id.clone();
        let expires = ticket.expires;
        drop(ticket);
        if let Some(open) = menu {
            open.connect(self.game, addresses[0], &self.cancel)?;
            sent(addresses[0]);
        } else {
            steam::play(self.game, addresses[0], stage.is_some(), &self.cancel)?;
        }
        let startup = crate::standby::startup_guard(self.game, menu);
        tokio::pin!(startup);
        let mut state = Admission::default();
        let mut released = stage.is_none();
        let expiration = Instant::now() + Duration::from_secs(expires.saturating_sub(now()));
        let mut deadline = expiration;
        let mut connected = false;
        let mut seen = Instant::now();
        let mut next = Instant::now() + Duration::from_secs(15);
        let mut world_ready = self.world_ready;
        loop {
            if !matches!(state.state(), State::Playing { .. }) {
                ensure!(now() < expires, "Истёк срок подключения. Повторите запуск.")
            }
            tokio::select! {
                stopped = &mut startup, if !connected => return stopped,
                _=tokio::time::sleep_until(expiration), if released && !matches!(state.state(), State::Playing { .. }) => {
                    bail!("Истёк срок подключения. Повторите запуск.");
                }
                _=tokio::time::sleep_until(deadline), if !released => {
                    bail!("Время подготовки истекло. Закройте GMod и повторите вход.");
                }
                _=async{if let Some(load)=stage {load.enter.notified().await}}, if !released => {
                    ensure!(state.runtime && stage.is_some_and(|m|m.phase()=="entering") && Instant::now()<deadline,
                        "Подготовка карты не завершена.");
                    pipe.write_all(b"P").await?;
                    released=true;
                }
                signal=async {
                    if !connected {pipe.connect().await?;connected=true;}
                    pipe.read_u8().await
                }=>{
                    let Ok(code)=signal else { return state.closed() };
                    if let Some(load)=stage {
                        match code {
                            b'M' if state.runtime && !released => {
                                deadline=deadline.min(Instant::now()+Duration::from_secs(120));
                                load.loaded()?;
                                continue;
                            }
                            b'J' if state.runtime => {load.request()?;continue;}
                            b'W' if !released => bail!("Вход до подтверждения игрока."),
                            _=>{}
                        }
                    }
                    if !state.byte(code)?{return state.closed()}
                    if state.runtime{let _=tokio::fs::remove_file(self.root.join(TICKET)).await;}
                    if state.world{
                        next=Instant::now();
                    }
                }
                _=tokio::time::sleep_until(next)=>{
                    match self.api.project_heartbeat(self.installed.project(), &id).await {
                        Ok(h)=>{
                            ensure!(h.expires>now(),"Сессия истекла.");
                            seen=Instant::now();
                            if h.admitted>0 && state.server==0{state.server=h.admitted;}
                            ensure!(state.server==0||state.server==h.admitted,"Сессия изменилась.");
                            next=Instant::now()+Duration::from_secs(if state.world && h.admitted==0{3}else{20});
                        }
                        Err(e)=>{
                            if !crate::api::network_error(&e) || seen.elapsed()>Duration::from_secs(65){return Err(e).context("Не удалось продлить допуск.")}
                            next=Instant::now()+Duration::from_secs(7);
                        }
                    }
                }
            }
            if matches!(state.state(), State::Playing { .. })
                && let Some(mark) = world_ready.take()
            {
                mark();
            }
            self.presence.send_if_modified(|view| {
                if view.state == state.state() {
                    false
                } else {
                    view.state = state.state();
                    true
                }
            });
        }
    }
    #[cfg(not(windows))]
    async fn bridge(
        &self,
        _launch: Launch,
        _addresses: Vec<std::net::SocketAddr>,
        _stage: Option<&MapLoad>,
        _menu: Option<&Menu>,
        _sent: impl FnOnce(std::net::SocketAddr),
    ) -> Result<()> {
        bail!("Windows required")
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn world_requires_both_signals() {
        let mut a = Admission::default();
        assert!(a.closed().is_err());
        assert!(a.byte(b'W').is_err());
        a.byte(b'R').unwrap();
        assert!(a.closed().is_err());
        a.byte(b'W').unwrap();
        assert_eq!(a.state(), State::Connecting);
        assert!(a.closed().is_err());
        a.server = 123;
        assert_eq!(a.state(), State::Playing { started: 123 });
        assert!(a.closed().is_ok());
        assert!(!a.byte(b'X').unwrap());
        let b = Admission {
            server: 123,
            ..Default::default()
        };
        assert_eq!(b.state(), State::Connecting);
    }
    #[cfg(windows)]
    #[tokio::test]
    async fn named_pipe_handoff() -> Result<()> {
        use tokio::io::AsyncWriteExt;
        use tokio::net::windows::named_pipe::{ClientOptions, ServerOptions};
        let name = format!(r"\\.\pipe\GrailWar-Test-{}", random_id());
        let mut server = ServerOptions::new()
            .access_outbound(false)
            .reject_remote_clients(true)
            .create(&name)?;
        let mut client = ClientOptions::new().read(false).open(&name)?;
        server.connect().await?;
        client.write_all(b"RWX").await?;
        let mut a = Admission {
            server: 55,
            ..Default::default()
        };
        a.byte(server.read_u8().await?)?;
        assert_eq!(a.state(), State::Connecting);
        a.byte(server.read_u8().await?)?;
        assert_eq!(a.state(), State::Playing { started: 55 });
        assert!(!a.byte(server.read_u8().await?)?);
        Ok(())
    }
}
