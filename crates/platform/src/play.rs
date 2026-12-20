//! Session ownership is independent from Discord availability. The launcher owns the RPC pipe.
//! The Runtime can only mark a world as ready for this randomly addressed launch.
use crate::{
    api::{Api, Launch, Server},
    identity::random_id,
    install::Installed,
    steam::{self, Game},
};
use anyhow::{Context, Result, bail, ensure};
use gw_presence::{State, View};
use gw_session::{TICKET, Ticket, now, seal};
use std::path::Path;
use tokio::{
    io::AsyncReadExt,
    sync::watch,
    time::{Duration, Instant, sleep, timeout},
};
use tokio_util::sync::CancellationToken;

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
}
impl GameSession<'_> {
    pub async fn run(&self) -> Result<()> {
        self.run_with(steam::play).await
    }
    pub(crate) async fn run_with(
        &self,
        launch_game: impl FnOnce(&Game, std::net::SocketAddr) -> Result<()>,
    ) -> Result<()> {
        let addresses = steam::resolve(&self.server.address).await?;
        let launch = self
            .api
            .begin(
                self.server,
                self.device,
                &self.installed.manifest,
                &self.installed.envelope,
                &self.game.build,
                &self.installed.components,
            )
            .await?;
        let id = launch.id.clone();
        let cancelled = self.cancel.clone();
        self.presence.send_modify(|p| p.state = State::Connecting);
        let result = tokio::select! {
            _=cancelled.cancelled()=>Ok(()),
            r=self.bridge(launch,addresses,launch_game)=>r
        };
        self.presence.send_modify(|p| p.state = State::Launcher);
        let _ = tokio::fs::remove_file(self.root.join(TICKET)).await;
        let _ = self.api.end(&id).await;
        result
    }
    #[cfg(windows)]
    async fn bridge(
        &self,
        launch: Launch,
        addresses: Vec<std::net::SocketAddr>,
        launch_game: impl FnOnce(&Game, std::net::SocketAddr) -> Result<()>,
    ) -> Result<()> {
        use tokio::net::windows::named_pipe::ServerOptions;
        let ticket = Ticket {
            id: launch.id,
            ticket: launch.ticket,
            expires: launch.expires,
            keys: launch.keys.unwrap_or_default(),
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
            .access_outbound(false)
            .max_instances(1)
            .create(ticket.pipe_name())?;
        // Current bridge acknowledges the push before /session returns. When
        // the connection was interrupted the signed periodic snapshot takes over.
        if !launch.ready {
            timeout(Duration::from_secs(52), async {
                let mut delay = Duration::from_millis(300);
                loop {
                    let h = self.api.heartbeat(&ticket.id).await?;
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
        seal(&self.root.join(TICKET), &ticket)?;
        let id = ticket.id.clone();
        let expires = ticket.expires;
        drop(ticket);
        launch_game(self.game, addresses[0])?;
        let mut state = Admission::default();
        let mut connected = false;
        let mut seen = Instant::now();
        let mut next = Instant::now() + Duration::from_secs(15);
        loop {
            if !matches!(state.state(), State::Playing { .. }) {
                ensure!(now() < expires, "Истёк срок подключения. Повторите запуск.")
            }
            tokio::select! {
                signal=async {
                    if !connected {pipe.connect().await?;connected=true;}
                    pipe.read_u8().await
                }=>{
                    let Ok(code)=signal else{
                        if state.world{return Ok(())}
                        bail!("Runtime завершился до входа на сервер.")
                    };
                    if !state.byte(code)?{return Ok(())}
                    if state.runtime{let _=tokio::fs::remove_file(self.root.join(TICKET)).await;}
                    if state.world{next=Instant::now();}
                }
                _=tokio::time::sleep_until(next)=>{
                    match self.api.heartbeat(&id).await {
                        Ok(h)=>{
                            ensure!(h.expires>now(),"Сессия истекла.");
                            seen=Instant::now();
                            if h.admitted>0 && state.server==0{state.server=h.admitted;}
                            ensure!(state.server==0||state.server==h.admitted,"Сессия изменилась.");
                            next=Instant::now()+Duration::from_secs(if state.world && h.admitted==0{3}else{20});
                        }
                        Err(e)=>{
                            if seen.elapsed()>Duration::from_secs(65){return Err(e).context("Не удалось продлить допуск.")}
                            next=Instant::now()+Duration::from_secs(7);
                        }
                    }
                }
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
        _launch_game: impl FnOnce(&Game, std::net::SocketAddr) -> Result<()>,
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
        assert!(a.byte(b'W').is_err());
        a.byte(b'R').unwrap();
        a.byte(b'W').unwrap();
        assert_eq!(a.state(), State::Connecting);
        a.server = 123;
        assert_eq!(a.state(), State::Playing { started: 123 });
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
