use crate::{
    activation::{Active, Layout},
    api::{Api, Bootstrap, Server},
    download::{Downloader, Limits, Reporter, progress, require_space},
    graphics::{Graphics, Selected, select},
    identity::random_id,
    metadata::Metadata,
    steam::{Game, running},
};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use fs2::FileExt;
use gw_session::{VERSION, atomic};
use gwp::{Asset, Envelope, Keys, Manifest, Secret, Vfs, digest, link, safe_join};
use semver::Version;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

pub struct Installed {
    pub manifest: Manifest,
    pub envelope: Envelope,
    pub envelope_id: String,
    pub components: BTreeMap<String, String>,
}
pub struct Update<'a> {
    pub root: &'a Path,
    pub game: &'a Game,
    pub api: &'a Api,
    pub bootstrap: &'a Bootstrap,
    pub server: &'a Server,
    pub device: &'a str,
    pub graphics: &'a Graphics,
    pub limits: Limits,
    pub full: bool,
    pub notify: Reporter,
    pub cancel: CancellationToken,
}
pub fn exclusive(root: &Path) -> Result<fs::File> {
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(safe_join(root, "client.lock", true)?)?;
    lock.try_lock_exclusive()
        .context("Установка уже выполняется.")?;
    Ok(lock)
}
fn collect_assets(m: &Manifest, binaries: &Selected) -> Vec<(Asset, String)> {
    m.packages
        .iter()
        .flat_map(|p| p.parts.iter())
        .map(|p| (p.asset.clone(), "gwp".into()))
        .chain(binaries.values().map(|v| (v.asset.clone(), "bin".into())))
        .collect()
}
fn check(cancel: &CancellationToken) -> Result<()> {
    ensure!(
        !cancel.is_cancelled(),
        "Операция отменена. Предыдущая версия сохранена."
    );
    Ok(())
}
// The last signed generation may be reused only when the authenticated
// server still names it. Broken cache entries take the normal repair path.
fn cached_manifest(
    layout: &Layout,
    active: &Active,
    api: &Api,
    server: &Server,
) -> Result<(Envelope, Manifest)> {
    ensure!(
        active.channel == server.channel
            && server.generation > 0
            && active.generation == server.generation,
        "stale manifest"
    );
    let file = safe_join(
        &layout.root.join("releases"),
        &format!("{}.json", active.manifest),
        false,
    )?;
    let meta = file.symlink_metadata()?;
    ensure!(
        !link(&meta) && meta.is_file() && meta.len() <= gwp::MAX_MANIFEST as u64 * 2,
        "invalid cached manifest"
    );
    let bytes = fs::read(file)?;
    ensure!(
        digest(&bytes) == active.manifest,
        "invalid cached manifest digest"
    );
    let env: Envelope = serde_json::from_slice(&bytes)?;
    let m = env.verify(&api.trust.keys()?, &server.channel, server.generation)?;
    ensure!(
        m.generation == server.generation,
        "different cached generation"
    );
    Ok((env, m))
}
fn ready_files(
    layout: &Layout,
    active: &Active,
    m: &Manifest,
    cancel: &CancellationToken,
) -> Result<bool> {
    let mut db = Metadata::open(&layout.root)?;
    db.transaction(|db| {
        // Native components are always rehashed immediately before launch.
        for (path, component) in &active.components {
            check(cancel)?;
            let target = safe_join(&layout.game, path, true)?;
            if !db.verify(&target, component.asset.size, &component.asset.sha256, true)? {
                return Ok(false);
            }
            if let Some(hash) = &component.original {
                let stock = safe_join(&layout.base.join("stock"), hash, false)?;
                ensure!(
                    gwp::file_hash(stock)? == *hash,
                    "Проверьте резервные копии библиотек игры."
                )
            }
        }
        let base = layout.addon();
        let mut count = 0;
        for (name, entry) in m.resolved() {
            check(cancel)?;
            if name.ends_with(".lua") {
                continue;
            }
            // check_unknown has already traversed the managed tree without following links.
            count += 1;
            if active.files.get(name) != Some(&entry.sha256)
                || !db.verify(&base.join(name), entry.size, &entry.sha256, false)?
            {
                return Ok(false);
            }
        }
        Ok(count == active.files.len())
    })
}
impl Update<'_> {
    pub async fn execute(&self) -> Result<Installed> {
        self.prepare(None).await
    }
    pub async fn recheck(&self, menu: &crate::standby::Menu) -> Result<Installed> {
        self.prepare(Some(menu)).await
    }
    async fn prepare(&self, menu: Option<&crate::standby::Menu>) -> Result<Installed> {
        let _lock = exclusive(self.root)?;
        let layout = if let Some(menu) = menu {
            menu.validate(self.game, self.api, self.server)?;
            Layout::in_use(&self.game.directory, self.root)?
        } else {
            ensure!(!running()?, "Закройте игру перед обновлением.");
            crate::uninstall::tracked_layout(self.root, &self.game.directory)?
        };
        let mut old = layout.current()?;
        layout.check_unknown(&old)?;
        let channel = &self.server.channel;
        let cached = if self.full {
            None
        } else {
            cached_manifest(&layout, &old, self.api, self.server).ok()
        };
        let fast = cached.is_some();
        if let Some(menu) = menu {
            ensure!(
                fast && menu.manifest() == old.manifest,
                "Выпуск изменился. Закройте GMod и обновите клиент."
            );
        }
        let (env, mut m) = match cached {
            Some(pair) => pair,
            None => self
                .api
                .manifest(channel, None)
                .await?
                .context("Для выбранного канала ещё нет выпуска.")?,
        };
        ensure!(
            Version::parse(VERSION)? >= Version::parse(&m.min_launcher)?,
            "Обновите GrailWar Launcher."
        );
        let floor = Metadata::open(self.root)?.floor(channel)?;
        ensure!(
            m.generation >= floor && (old.channel != *channel || m.generation >= old.generation),
            "Получена устаревшая версия."
        );
        ensure!(
            !m.packages.iter().any(|p| self
                .bootstrap
                .disabled
                .as_ref()
                .is_some_and(|v| v.contains(&p.id))),
            "Один из обязательных пакетов отключён."
        );
        let components = select(&m, self.bootstrap, self.game, self.graphics)?;
        let raw = serde_json::to_vec(&env)?;
        let id = digest(&raw);
        if old.channel == *channel && m.generation == old.generation {
            ensure!(
                id == old.manifest,
                "Версия манифеста повторно использована."
            )
        }
        let assets = collect_assets(&m, &components);
        let (full, report, cancel, paths) = (
            self.full,
            self.notify.clone(),
            self.cancel.clone(),
            layout.clone(),
        );
        let need = tokio::task::spawn_blocking(move || -> Result<Vec<(Asset, String)>> {
            let mut db = Metadata::open(&paths.root)?;
            db.transaction(|db| {
                let mut need = vec![];
                for (i, (a, ext)) in assets.iter().enumerate() {
                    check(&cancel)?;
                    report(progress("verify", i as u64, assets.len() as u64));
                    let file = paths.objects().join(format!("{}.{ext}", a.sha256));
                    if !db.verify(&file, a.size, &a.sha256, full)? {
                        need.push((a.clone(), ext.clone()));
                    }
                }
                Ok(need)
            })
        })
        .await??;
        if !need.is_empty() {
            ensure!(
                menu.is_none(),
                "Повреждены файлы. Закройте GMod для восстановления."
            );
            Downloader::new(
                &layout.objects(),
                self.limits.clone(),
                &self.api.trust.mirrors,
                self.notify.clone(),
                self.cancel.clone(),
            )?
            .fetch(&need)
            .await?;
            let mut db = Metadata::open(self.root)?;
            db.transaction(|db| {
                for (a, ext) in &need {
                    db.remember(
                        &layout.objects().join(format!("{}.{ext}", a.sha256)),
                        &a.sha256,
                    )?
                }
                Ok(())
            })?;
        }
        if fast && need.is_empty() && components == old.components && old.manifest == id {
            let (moved, previous, signed, token) = (layout.clone(), old, m, self.cancel.clone());
            let (ready, previous, signed) = tokio::task::spawn_blocking(move || -> Result<_> {
                Ok((
                    ready_files(&moved, &previous, &signed, &token)?,
                    previous,
                    signed,
                ))
            })
            .await??;
            if ready {
                check(&self.cancel)?;
                if let Some(menu) = menu {
                    menu.validate(self.game, self.api, self.server)?;
                } else {
                    ensure!(!running()?, "Игра уже запущена.");
                }
                let hashes = previous
                    .components
                    .into_iter()
                    .map(|(p, f)| (p, f.asset.sha256))
                    .collect();
                (self.notify)(progress("ready", 1, 1));
                return Ok(Installed {
                    manifest: signed,
                    envelope: env,
                    envelope_id: id,
                    components: hashes,
                });
            }
            old = previous;
            m = signed;
        }
        ensure!(
            menu.is_none(),
            "Нужно обновить клиент или графику. Закройте GMod и повторите."
        );
        let mut keys = Keys {
            signing: self.api.trust.keys()?,
            ..Keys::default()
        };
        if m.packages.iter().any(|p| p.encryption_key.is_some()) {
            let mut values=Zeroizing::new(self.api.json::<Vec<String>>(self.api.post("content").json(&serde_json::json!({
                "generation":m.generation,"channel":channel,"device":self.device,"manifest":digest(STANDARD.decode(&env.payload)?)
            }))).await?);
            for s in values.iter_mut() {
                keys.add_secret(Secret::new(gwp::key32(s)?))
            }
        }
        let updater = Activation {
            layout,
            old,
            manifest: m,
            keys,
            components,
            full,
            notify: self.notify.clone(),
            cancel: self.cancel.clone(),
        };
        let current = id.clone();
        let manifest = tokio::task::spawn_blocking(move || updater.apply(&current, &raw)).await??;
        let state = Layout::new(&self.game.directory, self.root)?.current()?;
        let hashes = state
            .components
            .into_iter()
            .map(|(p, f)| (p, f.asset.sha256))
            .collect();
        Ok(Installed {
            manifest,
            envelope: env,
            envelope_id: id,
            components: hashes,
        })
    }
}

struct Activation {
    layout: Layout,
    old: Active,
    manifest: Manifest,
    keys: Keys,
    components: Selected,
    full: bool,
    notify: Reporter,
    cancel: CancellationToken,
}
impl Activation {
    fn apply(self, id: &str, raw: &[u8]) -> Result<Manifest> {
        let Self {
            layout,
            old,
            manifest: m,
            keys,
            components,
            full,
            notify,
            cancel,
        } = self;
        let vfs = Vfs::mount(&layout.objects(), &m, &keys, 16)?;
        let mut db = Metadata::open(&layout.root)?;
        let all = m.resolved();
        let mut next = Active {
            transaction: random_id(),
            manifest: id.into(),
            channel: m.channel.clone(),
            generation: m.generation,
            components,
            files: BTreeMap::new(),
        };
        let mut reusable = BTreeSet::new();
        let mut extra = 0;
        db.transaction(|db| {
            for (i, (name, entry)) in all.iter().enumerate() {
                check(&cancel)?;
                if i % 64 == 0 {
                    notify(progress("inspect", i as u64, all.len() as u64))
                }
                if name.ends_with(".lua") {
                    if full {
                        vfs.copy_to(name, &mut std::io::sink())?;
                    }
                    continue;
                }
                next.files.insert(name.to_string(), entry.sha256.clone());
                if old.files.get(*name) == Some(&entry.sha256)
                    && db.verify(&layout.addon().join(name), entry.size, &entry.sha256, full)?
                {
                    reusable.insert(name.to_string());
                } else {
                    extra += entry.size
                }
            }
            Ok(())
        })?;
        let swap = next.files != old.files || reusable.len() != next.files.len();
        if swap {
            require_space(fs2::available_space(&layout.game)?, extra)?;
            let stage = layout.stage(&next.transaction)?;
            for (i, name) in next.files.keys().enumerate() {
                check(&cancel)?;
                if i % 16 == 0 {
                    notify(progress("install", i as u64, next.files.len() as u64))
                }
                let target = safe_join(&stage, name, true)?;
                if reusable.contains(name) {
                    let from = safe_join(&layout.addon(), name, false)?;
                    if fs::hard_link(&from, &target).is_ok() {
                        continue;
                    }
                }
                vfs.materialize(name, &stage)?;
            }
        }
        check(&cancel)?;
        let release = safe_join(&layout.root.join("releases"), &format!("{id}.json"), true)?;
        if !release.exists() || gwp::file_hash(&release)? != id {
            atomic(&release, raw)?;
        }
        drop(vfs);
        ensure!(
            !running()?,
            "Игра запущена во время подготовки. Закройте её и повторите проверку."
        );
        notify(progress("activate", 0, 1));
        layout.commit(&old, &next, swap)?;
        db.transaction(|db| {
            if swap {
                for (name, hash) in &next.files {
                    db.remember(&layout.addon().join(name), hash)?;
                }
            }
            db.record(&m.channel, m.generation)
        })?;
        layout.tidy(&next.transaction)?;
        notify(progress("ready", 1, 1));
        Ok(m)
    }
}
pub fn restore_graphics(root: &Path, game: &Game) -> Result<()> {
    let _lock = exclusive(root)?;
    ensure!(!running()?, "Сначала закройте игру.");
    crate::uninstall::tracked_layout(root, &game.directory)?.disable_optional()
}
pub fn cached_version(root: &Path, game: &Game) -> Result<Option<(u64, String)>> {
    let p = game.directory.join(".grailwar-platform/active.json");
    if !p.exists() {
        return Ok(None);
    }
    ensure!(
        !link(&p.symlink_metadata()?) && p.metadata()?.len() <= 64 * 1024 * 1024,
        "invalid installation metadata"
    );
    let state: Active = serde_json::from_slice(&fs::read(p)?)?;
    if !gwp::is_hash(&state.manifest)
        || !root
            .join("releases")
            .join(format!("{}.json", state.manifest))
            .is_file()
    {
        return Ok(None);
    }
    Ok(Some((state.generation, state.channel)))
}
pub fn clean(root: &Path, game: &Game) -> Result<u64> {
    let _lock = exclusive(root)?;
    ensure!(!running()?, "Сначала закройте игру.");
    let paths = crate::uninstall::tracked_layout(root, &game.directory)?;
    let current = paths.current()?;
    let mut keep = BTreeSet::new();
    for record in ["active.json", "previous.json"] {
        let f = paths.base.join(record);
        if !f.exists() {
            continue;
        }
        let state: Active = serde_json::from_slice(&fs::read(f)?)?;
        let data = fs::read(safe_join(
            &root.join("releases"),
            &format!("{}.json", state.manifest),
            false,
        )?)?;
        ensure!(
            digest(&data) == state.manifest,
            "Повреждён локальный манифест."
        );
        let env: Envelope = serde_json::from_slice(&data)?;
        let manifest = env.verify(&gw_session::Trust::load()?.keys()?, &state.channel, 1)?;
        for (asset, ext) in collect_assets(&manifest, &state.components) {
            keep.insert(format!("{}.{ext}", asset.sha256));
        }
    }
    let mut freed = 0;
    for e in fs::read_dir(paths.objects())? {
        let f = e?;
        let name = f.file_name().to_string_lossy().into_owned();
        let Some((hash, ext)) = name.split_once('.') else {
            continue;
        };
        if is_cache_file(hash, ext)
            && !keep.contains(&name)
            && f.file_type()?.is_file()
            && !link(&f.path().symlink_metadata()?)
        {
            freed += f.metadata()?.len();
            fs::remove_file(f.path())?;
        }
    }
    paths.tidy(&current.transaction)?;
    Ok(freed)
}
fn is_cache_file(hash: &str, ext: &str) -> bool {
    gwp::is_hash(hash) && matches!(ext, "gwp" | "bin" | "gwp.partial" | "bin.partial")
}
#[cfg(test)]
mod tests;
