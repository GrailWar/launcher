//! Early Steam startup. An open process handle is never persisted or reacquired after exit.
use crate::{
    api::{Api, Server},
    install::Installed,
    steam::Game,
};
use anyhow::{Result, ensure};
use std::{net::SocketAddr, path::PathBuf, sync::Arc};
use tokio_util::sync::CancellationToken;

#[derive(PartialEq, Debug)]
struct Binding {
    project: String,
    account: String,
    game: PathBuf,
    steam: PathBuf,
    build: String,
    branch: String,
    channel: String,
    generation: u64,
}
impl Binding {
    fn new(game: &Game, api: &Api, server: &Server, project: &str) -> Self {
        Self {
            project: project.to_owned(),
            account: api.account_key(),
            game: game.directory.clone(),
            steam: game.steam.clone(),
            build: game.build.clone(),
            branch: game.branch.clone(),
            channel: server.channel.clone(),
            generation: server.generation,
        }
    }
}

pub struct Menu {
    binding: Binding,
    manifest: String,
    pub(crate) lease: Arc<crate::gmod::LibraryLock>,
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

#[cfg(windows)]
async fn launched(game: &Game) -> Result<instance::Process> {
    loop {
        if let Some(process) = instance::Process::discover(game)? {
            return Ok(process);
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}

/// Bound the wait for the first Runtime signal to the lifetime of the game.
/// Once Runtime connects, the pipe reports disconnection without polling.
#[cfg(windows)]
pub(crate) async fn startup_guard(game: &Game, menu: Option<&Menu>) -> Result<()> {
    let started;
    let process = if let Some(menu) = menu {
        &menu.instance
    } else {
        started = launched(game).await?;
        &started
    };
    while process.alive() {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    anyhow::bail!("Игра закрылась до входа на сервер.")
}

impl Menu {
    pub fn project(&self) -> &str {
        &self.binding.project
    }
    #[cfg(windows)]
    pub(crate) async fn open(
        game: &Game,
        api: &Api,
        server: &Server,
        installed: &Installed,
        cancel: &CancellationToken,
        lease: Arc<crate::gmod::LibraryLock>,
    ) -> Result<Self> {
        use anyhow::Context;
        use tokio::time::{Duration, timeout};
        ensure!(
            api.logged_in()
                && server.generation > 0
                && server.generation == installed.manifest.generation
                && server.channel == installed.manifest.channel,
            "Сначала обновите информацию о выпуске."
        );
        lease.validate(&game.directory)?;
        game.recheck()?;
        ensure!(
            !crate::steam::running()?,
            "Уже открыт Garry’s Mod. Закройте его для предварительного запуска."
        );
        ensure!(!cancel.is_cancelled(), "Запуск отменён.");
        std::process::Command::new(&game.steam)
            .args(arguments())
            .args(game.display.arguments())
            .spawn()
            .context("Не удалось открыть Steam.")?;
        let instance = tokio::select! {
            _ = cancel.cancelled() => anyhow::bail!("Ожидание отменено. Если Steam уже открыл GMod, закройте его вручную."),
            result = timeout(Duration::from_secs(90), launched(game)) =>
                result.context("Steam не открыл GMod x64. Проверьте запросы Steam и повторите запуск.")??,
        };
        Ok(Self {
            binding: Binding::new(game, api, server, installed.project()),
            manifest: installed.envelope_id.clone(),
            lease,
            instance,
        })
    }
    #[cfg(not(windows))]
    pub(crate) async fn open(
        _: &Game,
        _: &Api,
        _: &Server,
        _: &Installed,
        _: &CancellationToken,
        _: Arc<crate::gmod::LibraryLock>,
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
    pub(crate) fn validate(
        &self,
        game: &Game,
        api: &Api,
        server: &Server,
        project: &str,
    ) -> Result<()> {
        self.lease.validate(&game.directory)?;
        game.recheck()?;
        ensure!(
            self.binding == Binding::new(game, api, server, project) && api.logged_in(),
            "Изменился проект, аккаунт, канал или выпуск. Закройте GMod и запустите заново."
        );
        self.check_process(game)
    }
    fn check_process(&self, _game: &Game) -> Result<()> {
        ensure!(self.alive(), "Предварительно запущенная игра закрыта.");
        #[cfg(windows)]
        ensure!(
            instance::Process::discover(_game)?.is_some_and(|p| p.pid == self.instance.pid)
                && self.alive(),
            "Запущена другая копия игры. Закройте GMod и повторите."
        );
        Ok(())
    }
    pub(crate) fn connect(
        &self,
        game: &Game,
        addr: SocketAddr,
        cancel: &CancellationToken,
    ) -> Result<()> {
        self.lease.validate(&game.directory)?;
        game.recheck()?;
        self.check_process(game)?;
        ensure!(!cancel.is_cancelled(), "Вход отменён.");
        std::process::Command::new(&self.binding.steam)
            .arg(destination(addr)?)
            .spawn()?;
        Ok(())
    }
}

#[cfg(windows)]
mod instance {
    use super::*;
    use std::collections::BTreeMap;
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
    // The browser and its renderers are one game only when every process
    // descends from the same root. Reject other roots and stale parent cycles.
    fn primary(snapshot: &[(u32, u32)]) -> Option<u32> {
        let parents: BTreeMap<_, _> = snapshot.iter().copied().collect();
        if parents.len() != snapshot.len() {
            return None;
        }
        let root = *parents
            .iter()
            .find(|(_, parent)| !parents.contains_key(*parent))?
            .0;
        for &pid in parents.keys() {
            let mut current = pid;
            for _ in 0..parents.len() {
                if current == root {
                    break;
                }
                current = *parents.get(&current)?;
            }
            if current != root {
                return None;
            }
        }
        Some(root)
    }
    // CEF can retire a renderer between the snapshot and OpenProcess. Retry only
    // if a new snapshot confirms its exit and still has the same unique root.
    fn check_helpers(
        root: u32,
        mut snapshot: Vec<(u32, u32)>,
        mut same_image: impl FnMut(u32) -> Result<bool>,
        mut refresh: impl FnMut() -> Result<Vec<(u32, u32)>>,
    ) -> Result<()> {
        let mut retries = 2;
        'scan: loop {
            for &(child, _) in &snapshot {
                if child == root {
                    continue;
                }
                match same_image(child) {
                    Ok(same) => ensure!(same, "Открыта другая копия игры."),
                    Err(error) => {
                        if retries == 0 {
                            return Err(error);
                        }
                        let current = refresh()?;
                        if primary(&current) != Some(root)
                            || current.iter().any(|&(pid, _)| pid == child)
                        {
                            return Err(error);
                        }
                        snapshot = current;
                        retries -= 1;
                        continue 'scan;
                    }
                }
            }
            return Ok(());
        }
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
            let snapshot = crate::steam::game_processes()?;
            let Some(pid) = primary(&snapshot) else {
                return Ok(None);
            };
            let (process, image) = Self::image(pid)?;
            if !process.alive()
                || !image
                    .file_name()
                    .is_some_and(|n| n.eq_ignore_ascii_case("gmod_win64.exe"))
            {
                return Ok(None);
            }
            let expected = game.directory.join("gmod_win64.exe").canonicalize()?;
            ensure!(
                image.canonicalize()? == expected,
                "Открыта игра из другой библиотеки Steam."
            );
            check_helpers(
                pid,
                snapshot,
                |child| {
                    let (_, path) = Self::image(child)?;
                    Ok(path.canonicalize()? == expected)
                },
                crate::steam::game_processes,
            )?;
            Ok(process.alive().then_some(process))
        }
    }
    #[test]
    fn same_image_helpers_are_one_game() {
        assert_eq!(primary(&[]), None);
        assert_eq!(primary(&[(7, 1)]), Some(7));
        assert_eq!(primary(&[(5, 7), (7, 1), (12, 7), (4, 12)]), Some(7));
        assert_eq!(primary(&[(5, 7), (7, 1), (8, 1)]), None);
        assert_eq!(primary(&[(5, 7), (7, 5)]), None);
        assert_eq!(primary(&[(7, 1), (4, 5), (5, 4)]), None);
        assert_eq!(primary(&[(7, 1), (7, 2)]), None);
    }
    #[test]
    fn renderer_exit_requires_a_fresh_unambiguous_tree() -> Result<()> {
        let initial = vec![(7, 1), (5, 7)];
        let mut checked = Vec::new();
        check_helpers(
            7,
            initial.clone(),
            |child| {
                checked.push(child);
                ensure!(child != 5, "exited");
                Ok(child == 9)
            },
            || Ok(vec![(7, 1), (9, 7)]),
        )?;
        assert_eq!(checked, [5, 9]);
        for current in [initial.clone(), vec![(8, 1)], vec![(7, 1), (9, 1)], vec![]] {
            assert!(
                check_helpers(
                    7,
                    initial.clone(),
                    |_| anyhow::bail!("unreadable"),
                    || Ok(current.clone()),
                )
                .is_err()
            );
        }
        assert!(check_helpers(7, initial, |_| Ok(false), || panic!("foreign image")).is_err());
        Ok(())
    }
    #[test]
    #[ignore = "read-only check of an already running local x64 GMod"]
    fn running_installation() -> Result<()> {
        let game = crate::steam::discover(None)?;
        let main = Process::discover(&game)?.ok_or_else(|| anyhow::anyhow!("GMod not running"))?;
        let snapshot = crate::steam::game_processes()?;
        assert_eq!(primary(&snapshot), Some(main.pid));
        assert!(main.alive() && crate::steam::running()?);
        println!(
            "Running GMod x64: {} processes, one installation",
            snapshot.len()
        );
        Ok(())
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
    fn project_switch_during_preload() -> Result<()> {
        let home = tempfile::tempdir()?;
        let api = Api::new(home.path(), "launcher")?;
        let game = Game {
            build: "42".into(),
            branch: "public".into(),
            steam: home.path().join("steam.exe"),
            directory: home.path().join("GarrysMod"),
            display: Default::default(),
        };
        let server: Server = serde_json::from_value(
            serde_json::json!({"id":"one","address":"127.0.0.1:27015","state":"LOBBY","age":0,"channel":"production","generation":1}),
        )?;
        assert_ne!(
            Binding::new(&game, &api, &server, "amber"),
            Binding::new(&game, &api, &server, "frost")
        );
        Ok(())
    }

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

// A copy of the test runner in a disposable Steam library holds the handle
// used by the normal Windows process checks. It only waits for stdin to close.
#[cfg(all(test, windows))]
#[test]
#[ignore = "child of the isolated prepared-menu test"]
fn menu_fixture() {
    use std::io::Read;
    if std::env::var_os("GW_STANDBY_FIXTURE").is_some() {
        let _ = std::io::stdin().read(&mut [0u8; 1]);
    }
}

#[cfg(all(test, windows))]
pub(crate) async fn exercise(
    update: &crate::install::Update<'_>,
    installed: &Installed,
) -> Result<()> {
    use std::{
        fs,
        process::{Command, Stdio},
    };
    let game = update.game;
    ensure!(game.directory.starts_with(update.root) && !crate::steam::running()?);
    let path = game.directory.join("gmod_win64.exe");
    fs::copy(std::env::current_exe()?, &path)?;
    let mut child = Command::new(&path)
        .args(["--exact", "standby::menu_fixture", "--ignored"])
        .env("GW_STANDBY_FIXTURE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()?;
    let result = async {
        let instance =
            tokio::time::timeout(std::time::Duration::from_secs(5), launched(game)).await??;
        ensure!(instance.pid == child.id());
        let open = Menu {
            instance,
            binding: Binding::new(game, update.api, update.server, installed.project()),
            manifest: installed.envelope_id.clone(),
            lease: Arc::new(crate::gmod::LibraryLock::acquire(&game.directory)?),
        };
        ensure!(
            open.validate(game, update.api, update.server, "other")
                .is_err()
        );
        ensure!(crate::gmod::LibraryLock::acquire(&game.directory).is_err());
        let mut newer = update.server.clone();
        newer.generation += 1;
        ensure!(
            open.validate(game, update.api, &newer, installed.project())
                .is_err()
        );
        let guest = tempfile::tempdir()?;
        let api = Api::new(guest.path(), "launcher")?;
        ensure!(
            open.validate(game, &api, update.server, installed.project())
                .is_err()
        );
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        ensure!(
            open.connect(game, "127.0.0.1:27015".parse()?, &cancelled)
                .unwrap_err()
                .to_string()
                == "Вход отменён."
        );
        for _ in 0..2 {
            let current = update.recheck(&open).await?;
            ensure!(
                current.envelope_id == installed.envelope_id
                    && current.components == installed.components
            );
        }
        let runtime = game
            .directory
            .join("garrysmod/lua/bin/gmcl_grailwar_win64.dll");
        let before = fs::read(&runtime)?;
        fs::write(&runtime, b"damaged")?;
        ensure!(update.recheck(&open).await.is_err());
        ensure!(fs::read(&runtime)? == b"damaged");
        fs::write(&runtime, before)?;
        update.recheck(&open).await?;
        Ok::<_, anyhow::Error>(open)
    }
    .await;
    drop(child.stdin.take());
    ensure!(child.wait()?.success());
    let open = result?;
    ensure!(!open.alive() && update.recheck(&open).await.is_err());
    let stopped = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        startup_guard(game, Some(&open)),
    )
    .await?;
    ensure!(stopped.is_err(), "lost the original process handle");
    Ok(())
}
