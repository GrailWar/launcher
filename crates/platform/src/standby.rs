//! Early Steam startup. An open process handle is never persisted or reacquired after exit.
use crate::{
    api::{Api, Server},
    install::Installed,
    steam::Game,
};
use anyhow::{Result, ensure};
use std::{net::SocketAddr, path::PathBuf};
use tokio_util::sync::CancellationToken;

#[derive(PartialEq, Debug)]
struct Binding {
    account: String,
    game: PathBuf,
    steam: PathBuf,
    build: String,
    channel: String,
    generation: u64,
}
impl Binding {
    fn new(game: &Game, api: &Api, server: &Server) -> Self {
        Self {
            account: api.account_key(),
            game: game.directory.clone(),
            steam: game.steam.clone(),
            build: game.build.clone(),
            channel: server.channel.clone(),
            generation: server.generation,
        }
    }
}

pub struct Menu {
    binding: Binding,
    manifest: String,
    #[cfg(windows)]
    instance: instance::Process,
}

// Local folder addons include grailwar_managed. Never pass -noaddons here.
fn arguments() -> [&'static str; 4] {
    ["-applaunch", crate::steam::APP_ID, "-64bit", "-noworkshop"]
}
fn destination(addr: SocketAddr) -> Result<String> {
    ensure!(
        addr.is_ipv4()
            && !addr.ip().is_unspecified()
            && !addr.ip().is_multicast()
            && addr.port() != 0,
        "Некорректный адрес игры."
    );
    Ok(format!("steam://connect/{addr}"))
}
impl Menu {
    #[cfg(windows)]
    pub async fn open(
        game: &Game,
        api: &Api,
        server: &Server,
        installed: &Installed,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        use anyhow::Context;
        use tokio::time::{Duration, Instant, sleep};
        ensure!(
            api.logged_in()
                && server.generation > 0
                && server.generation == installed.manifest.generation
                && server.channel == installed.manifest.channel,
            "Сначала обновите информацию о выпуске."
        );
        ensure!(
            !crate::steam::running()?,
            "Уже открыт Garry’s Mod. Закройте его для предварительного запуска."
        );
        ensure!(!cancel.is_cancelled(), "Запуск отменён.");
        std::process::Command::new(&game.steam)
            .args(arguments())
            .spawn()
            .context("Не удалось открыть Steam.")?;
        let until = Instant::now() + Duration::from_secs(90);
        loop {
            tokio::select! {
                _ = cancel.cancelled() => anyhow::bail!("Ожидание отменено. Если Steam уже открыл GMod, закройте его вручную."),
                _ = sleep(Duration::from_millis(500)) => {}
            }
            if let Some(instance) = instance::Process::discover(game)? {
                return Ok(Self {
                    binding: Binding::new(game, api, server),
                    manifest: installed.envelope_id.clone(),
                    instance,
                });
            }
            ensure!(
                Instant::now() < until,
                "Steam не открыл GMod x64. Проверьте запросы Steam и повторите запуск."
            );
        }
    }
    #[cfg(not(windows))]
    pub async fn open(
        _: &Game,
        _: &Api,
        _: &Server,
        _: &Installed,
        _: &CancellationToken,
    ) -> Result<Self> {
        anyhow::bail!("Windows required")
    }
    pub fn alive(&self) -> bool {
        #[cfg(windows)]
        {
            self.instance.alive()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
    pub(crate) fn manifest(&self) -> &str {
        &self.manifest
    }
    pub(crate) fn validate(&self, game: &Game, api: &Api, server: &Server) -> Result<()> {
        ensure!(
            self.binding == Binding::new(game, api, server) && api.logged_in(),
            "Изменился аккаунт, канал или выпуск. Закройте GMod и запустите заново."
        );
        self.check_process()
    }
    fn check_process(&self) -> Result<()> {
        ensure!(self.alive(), "Предварительно запущенная игра закрыта.");
        #[cfg(windows)]
        ensure!(
            crate::steam::game_pids()? == [self.instance.pid] && self.alive(),
            "Запущена другая копия игры. Закройте GMod и повторите."
        );
        Ok(())
    }
    pub(crate) fn connect(&self, addr: SocketAddr) -> Result<()> {
        self.check_process()?;
        std::process::Command::new(&self.binding.steam)
            .arg(destination(addr)?)
            .spawn()?;
        Ok(())
    }
}

#[cfg(windows)]
mod instance {
    use super::*;
    use std::os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    };
    use windows_sys::Win32::{
        Foundation::WAIT_TIMEOUT,
        System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            QueryFullProcessImageNameW, WaitForSingleObject,
        },
    };
    pub(super) struct Process {
        pub(super) pid: u32,
        handle: OwnedHandle,
    }
    impl Process {
        pub(super) fn alive(&self) -> bool {
            // The handle remains bound to the original process even if Windows reuses its PID.
            unsafe { WaitForSingleObject(self.handle.as_raw_handle(), 0) == WAIT_TIMEOUT }
        }
        fn image(pid: u32) -> Result<(Self, PathBuf)> {
            let mut path = vec![0u16; 32768];
            let mut size = path.len() as u32;
            // Only query the executable path and observe exit. No memory access or termination rights.
            let handle = unsafe {
                let raw = OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    0,
                    pid,
                );
                if raw.is_null() {
                    return Err(std::io::Error::last_os_error().into());
                }
                let owned = OwnedHandle::from_raw_handle(raw);
                if QueryFullProcessImageNameW(raw, 0, path.as_mut_ptr(), &mut size) == 0 {
                    return Err(std::io::Error::last_os_error().into());
                }
                owned
            };
            Ok((
                Self { pid, handle },
                std::ffi::OsString::from_wide(&path[..size as usize]).into(),
            ))
        }
        pub(super) fn discover(game: &Game) -> Result<Option<Self>> {
            let pids = crate::steam::game_pids()?;
            let [pid] = pids.as_slice() else {
                return Ok(None);
            };
            let (process, image) = Self::image(*pid)?;
            if !process.alive()
                || !image
                    .file_name()
                    .is_some_and(|n| n.eq_ignore_ascii_case("gmod_win64.exe"))
            {
                return Ok(None);
            }
            ensure!(
                image.canonicalize()? == game.directory.join("gmod_win64.exe").canonicalize()?,
                "Открыта игра из другой библиотеки Steam."
            );
            Ok(Some(process))
        }
    }
    #[test]
    fn current_process_is_not_gmod() -> Result<()> {
        let (p, path) = Process::image(std::process::id())?;
        assert!(p.alive());
        assert_eq!(
            path.canonicalize()?,
            std::env::current_exe()?.canonicalize()?
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn startup_is_local_only() {
        assert_eq!(arguments(), ["-applaunch", "4000", "-64bit", "-noworkshop"]);
        assert_eq!(
            destination("127.0.0.1:27015".parse().unwrap()).unwrap(),
            "steam://connect/127.0.0.1:27015"
        );
        for value in ["0.0.0.0:1", "127.0.0.1:0", "224.1.2.3:80", "[::1]:1234"] {
            assert!(destination(value.parse().unwrap()).is_err());
        }
    }

    #[test]
    fn running_layout_never_repairs_or_replaces() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let game = tmp.path().join("game");
        let cache = tmp.path().join("cache");
        std::fs::create_dir(&game)?;
        std::fs::create_dir(&cache)?;
        assert!(crate::activation::Layout::in_use(&game, &cache).is_err());
        assert!(!game.join("garrysmod").exists());
        let layout = crate::activation::Layout::new(&game, &cache)?;
        crate::activation::Layout::in_use(&game, &cache)?;
        let pending = layout.base.join("pending.json");
        std::fs::write(&pending, b"unfinished")?;
        assert!(crate::activation::Layout::in_use(&game, &cache).is_err());
        assert_eq!(std::fs::read(&pending)?, b"unfinished");
        Ok(())
    }
}

// Used only by the loopback journey. The temporary game directory belongs to the
// test, and the child is a copy of this test runner waiting for stdin to close.
#[cfg(all(test, windows))]
#[test]
#[ignore = "child process for the isolated client journey"]
fn menu_fixture() {
    use std::io::Read;
    if std::env::var_os("GW_STANDBY_FIXTURE").is_none() {
        return;
    }
    let _ = std::io::stdin().read(&mut [0u8; 1]);
}

#[cfg(all(test, windows))]
pub(crate) async fn exercise(
    update: &crate::install::Update<'_>,
    installed: &Installed,
) -> Result<()> {
    use std::process::{Command, Stdio};
    let game = update.game;
    ensure!(game.branch == "test" && !crate::steam::running()?);
    let path = game.directory.join("gmod_win64.exe");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    std::io::copy(
        &mut std::fs::File::open(std::env::current_exe()?)?,
        &mut file,
    )?;
    drop(file);
    let mut child = Command::new(&path)
        .args(["--exact", "standby::menu_fixture", "--ignored"])
        .env("GW_STANDBY_FIXTURE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()?;
    let process = instance::Process::discover(game)?
        .ok_or_else(|| anyhow::anyhow!("missing menu fixture"))?;
    ensure!(process.pid == child.id());
    let menu = Menu {
        instance: process,
        binding: Binding::new(game, update.api, update.server),
        manifest: installed.envelope_id.clone(),
    };
    let mut changed = update.server.clone();
    changed.generation += 1;
    ensure!(menu.validate(game, update.api, &changed).is_err());
    let start = std::time::Instant::now();
    ensure!(update.recheck(&menu).await?.envelope_id == installed.envelope_id);
    println!(
        "signed cached preflight in running client {:?}",
        start.elapsed()
    );
    let runtime = game
        .directory
        .join("garrysmod/lua/bin/gmcl_grailwar_win64.dll");
    let original = std::fs::read(&runtime)?;
    std::fs::write(&runtime, b"damaged")?;
    ensure!(update.recheck(&menu).await.is_err());
    ensure!(std::fs::read(&runtime)? == b"damaged");
    std::fs::write(&runtime, original)?;
    drop(child.stdin.take());
    ensure!(child.wait()?.success() && !menu.alive());
    ensure!(update.recheck(&menu).await.is_err());
    drop(menu);
    std::fs::remove_file(path)?;
    Ok(())
}
