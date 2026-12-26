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
    pub envelope_id: String,
    pub components: BTreeMap<String, String>,
    pub(crate) selection: Selection,
}

/// Keep the signed payload digest and the same selection for keys, admission
/// and Runtime. The large base64 envelope stays on disk during the game.
pub(crate) struct Selection {
    payload_hash: String,
    pub(crate) modules: Option<Vec<String>>,
}
impl Selection {
    fn resolve(
        m: &mut Manifest,
        env: &Envelope,
        prefs: &BTreeMap<String, bool>,
        build: &str,
    ) -> Result<Self> {
        // Check the complete release: filtering can remove every optional module.
        let modular = m.packages.iter().any(|p| p.module.is_some());
        m.select_modules(prefs, Some(build))?;
        Ok(Self {
            payload_hash: digest(STANDARD.decode(&env.payload)?),
            modules: modular.then(|| m.packages.iter().map(|p| p.id.clone()).collect()),
        })
    }

    pub(crate) fn request(&self, m: &Manifest, device: &str, build: &str) -> serde_json::Value {
        let mut body = serde_json::json!({
            "generation":m.generation, "channel":m.channel, "device":device,
            "manifest":self.payload_hash,
        });
        // Legacy Web Core accepts only these four fields when issuing content keys.
        if let Some(ids) = &self.modules {
            body["modules"] = serde_json::json!(ids);
            body["build"] = build.into();
        }
        body
    }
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
        .chain(
            binaries
                .values()
                .filter(|v| !v.asset.urls.is_empty())
                .map(|v| (v.asset.clone(), "bin".into())),
        )
        .collect()
}
pub(crate) fn module_hashes(m: &Manifest) -> BTreeMap<String, String> {
    m.packages
        .iter()
        .filter(|p| p.module.is_some())
        .map(|p| (p.id.clone(), p.parts[0].asset.sha256.clone()))
        .collect()
}
pub(crate) fn check(cancel: &CancellationToken) -> Result<()> {
    ensure!(
        !cancel.is_cancelled(),
        "Операция отменена. Предыдущая версия сохранена."
    );
    Ok(())
}
/// One byte counter per phase. A single map can be larger than all other
/// files combined, so cancellation and progress also run between blocks.
pub(crate) struct FileProgress<'a> {
    phase: &'static str,
    notify: &'a Reporter,
    cancel: &'a CancellationToken,
    total: u64,
    offset: u64,
    reported: u64,
}
impl<'a> FileProgress<'a> {
    pub(crate) fn new(
        phase: &'static str,
        total: u64,
        notify: &'a Reporter,
        cancel: &'a CancellationToken,
    ) -> Self {
        notify(progress(phase, 0, total));
        Self {
            phase,
            notify,
            cancel,
            total,
            offset: 0,
            reported: 0,
        }
    }
    pub(crate) fn file(&mut self, size: u64) -> impl FnMut(u64) -> Result<()> + '_ {
        let start = self.offset;
        self.offset += size;
        move |bytes| {
            let done = start + bytes.min(size);
            if done > self.reported && (done == self.total || done - self.reported >= 1 << 20) {
                (self.notify)(progress(self.phase, done, self.total));
                self.reported = done;
            }
            check(self.cancel)
        }
    }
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
    verified_release(&layout.root, active, &api.trust)
}
pub(crate) fn verified_release(
    root: &Path,
    active: &Active,
    trust: &gw_session::Trust,
) -> Result<(Envelope, Manifest)> {
    let file = safe_join(
        &root.join("releases"),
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
    let m = env.verify(&trust.keys()?, &active.channel, active.generation)?;
    ensure!(
        m.generation == active.generation,
        "different cached generation"
    );
    Ok((env, m))
}
/// The envelope covers the full release. Resolve overlays only for modules
/// that were actually installed, even when today's preferences differ.
pub(crate) fn installed_release(
    root: &Path,
    active: &Active,
    trust: &gw_session::Trust,
) -> Result<Manifest> {
    let (_, mut manifest) = verified_release(root, active, trust)?;
    // In a mixed release the last optional module may be disabled. An
    // empty selection then leaves only the legacy packages in the profile.
    if !active.modules.is_empty() || manifest.packages.iter().any(|p| p.module.is_some()) {
        let selected = manifest
            .packages
            .iter()
            .map(|p| (p.id.clone(), active.modules.contains_key(&p.id)))
            .collect();
        manifest.select_modules(&selected, None)?;
        ensure!(
            module_hashes(&manifest) == active.modules,
            "Неверный список установленных модулей."
        );
    }
    Ok(manifest)
}
/// A tool can overwrite bytes in place and preserve both Windows timestamps.
/// Hash every selected object and extracted file, including on the fast path.
pub(crate) fn verified_file(
    path: &Path,
    length: u64,
    expected: &str,
    progress: impl FnMut(u64) -> Result<()>,
) -> Result<bool> {
    let before = match path.symlink_metadata() {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        before.is_file() && !link(&before),
        "Недопустимая ссылка в управляемом каталоге."
    );
    if before.len() != length || gwp::file_hash_with(path, progress)? != expected {
        return Ok(false);
    }
    let after = path.symlink_metadata()?;
    ensure!(
        after.is_file()
            && !link(&after)
            && after.len() == length
            && after.modified()? == before.modified()?,
        "Файл изменился во время проверки."
    );
    Ok(true)
}
fn ready_files(
    layout: &Layout,
    active: &Active,
    m: &Manifest,
    cancel: &CancellationToken,
    notify: &Reporter,
) -> Result<bool> {
    let files = m.resolved();
    let total = files
        .iter()
        .filter(|(name, _)| active.files.contains_key(**name))
        .map(|(_, f)| f.size)
        .chain(active.components.values().map(|f| f.asset.size))
        .sum();
    let mut meter = FileProgress::new("inspect", total, notify, cancel);
    for (path, component) in &active.components {
        check(cancel)?;
        let Ok(target) = safe_join(&layout.game, path, false) else {
            return Ok(false);
        };
        let asset = &component.asset;
        // Standalone legacy BIN objects were already hashed with the downloads.
        if !verified_file(&target, asset.size, &asset.sha256, meter.file(asset.size))?
            || (asset.urls.is_empty()
                && !verified_file(
                    &layout.objects().join(format!("{}.bin", asset.sha256)),
                    asset.size,
                    &asset.sha256,
                    |_| check(cancel),
                )?)
        {
            return Ok(false);
        }
        if let Some(hash) = &component.original {
            let stock = safe_join(&layout.base.join("stock"), hash, false)?;
            ensure!(
                gwp::file_hash_with(stock, |_| check(cancel))? == *hash,
                "Проверьте резервные копии библиотек игры."
            )
        }
    }
    let base = layout.addon();
    let mut checked = 0;
    for (name, entry) in files {
        check(cancel)?;
        if name.ends_with(".lua") || active.components.contains_key(name) {
            continue;
        }
        // check_unknown has already traversed the managed tree without following links.
        if active.files.get(name) != Some(&entry.sha256)
            || !verified_file(
                &base.join(name),
                entry.size,
                &entry.sha256,
                meter.file(entry.size),
            )?
        {
            return Ok(false);
        }
        checked += 1;
    }
    Ok(checked == active.files.len())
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
            let layout = crate::engine::profile(self.root)?;
            // Recovery has completed. Reclaim staging left by a process exit
            // before a journal was written, even on a subsequent fast launch.
            layout.tidy()?;
            layout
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
                .manifest(channel)
                .await?
                .context("Для выбранного канала ещё нет выпуска.")?,
        };
        ensure!(
            Version::parse(VERSION)? >= Version::parse(&m.min_launcher)?,
            "Обновите GrailWar Launcher."
        );
        let floor = Metadata::open(self.root)?.floor(channel)?;
        ensure!(
            m.generation >= floor
                && m.generation >= self.server.generation
                && (old.channel != *channel || m.generation >= old.generation),
            "Получена устаревшая версия."
        );
        let selection = Selection::resolve(&mut m, &env, &self.graphics.modules, &self.game.build)?;
        let signing = self.api.trust.package_keys(&m)?;
        let mut components = select(&m, self.bootstrap, self.game)?;
        if menu.is_some() {
            for pkg in &m.packages {
                for f in &pkg.files {
                    if let Some(c) = pkg.component(f) {
                        components.insert(f.path.clone(), c);
                    }
                }
            }
        }
        let raw = serde_json::to_vec(&env)?;
        drop(env);
        let id = digest(&raw);
        if old.channel == *channel && m.generation == old.generation {
            ensure!(
                id == old.manifest,
                "Версия манифеста повторно использована."
            )
        }
        let assets = collect_assets(&m, &components);
        let (report, cancel, objects) =
            (self.notify.clone(), self.cancel.clone(), layout.objects());
        let need = tokio::task::spawn_blocking(move || -> Result<Vec<(Asset, String)>> {
            let mut need = vec![];
            let total = assets.iter().map(|(a, _)| a.size).sum();
            let mut meter = FileProgress::new("verify", total, &report, &cancel);
            for (a, ext) in assets {
                check(&cancel)?;
                let file = objects.join(format!("{}.{ext}", a.sha256));
                if !verified_file(&file, a.size, &a.sha256, meter.file(a.size))? {
                    need.push((a, ext));
                }
            }
            Ok(need)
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
        }
        if fast
            && need.is_empty()
            && components == old.components
            && old.manifest == id
            && old.modules == module_hashes(&m)
        {
            let (moved, previous, signed, token) = (layout.clone(), old, m, self.cancel.clone());
            let report = self.notify.clone();
            let (ready, previous, signed) = tokio::task::spawn_blocking(move || -> Result<_> {
                Ok((
                    ready_files(&moved, &previous, &signed, &token, &report)?,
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
                    selection,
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
            signing,
            ..Keys::default()
        };
        if m.packages.iter().any(|p| p.encryption_key.is_some()) {
            let body = selection.request(&m, self.device, &self.game.build);
            let mut values = Zeroizing::new(
                self.api
                    .json::<Vec<String>>(self.api.post("content").json(&body))
                    .await?,
            );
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
            full: self.full,
            notify: self.notify.clone(),
            cancel: self.cancel.clone(),
        };
        let current = id.clone();
        let manifest = tokio::task::spawn_blocking(move || updater.apply(&current, &raw)).await??;
        let state = crate::engine::profile(self.root)?.current()?;
        let hashes = state
            .components
            .into_iter()
            .map(|(p, f)| (p, f.asset.sha256))
            .collect();
        Ok(Installed {
            manifest,
            selection,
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
        let db = Metadata::open(&layout.root)?;
        let all = m.resolved();
        let mut next = Active {
            transaction: random_id(),
            manifest: id.into(),
            channel: m.channel.clone(),
            generation: m.generation,
            components,
            modules: module_hashes(&m),
            files: BTreeMap::new(),
        };
        let mut reusable = BTreeSet::new();
        let mut extra = 0;
        let total = all.values().map(|f| f.size).sum();
        let mut inspect = FileProgress::new("inspect", total, &notify, &cancel);
        let mut install_bytes = 0;
        for (name, entry) in &all {
            check(&cancel)?;
            let mut report = inspect.file(entry.size);
            if let Some(c) = next.components.get(*name) {
                let file = safe_join(&layout.objects(), &format!("{}.bin", c.asset.sha256), true)?;
                if !verified_file(&file, entry.size, &entry.sha256, &mut report)? {
                    let mut tmp = tempfile::NamedTempFile::new_in(layout.objects())?;
                    vfs.copy_to_with(name, &mut tmp, report)?;
                    tmp.as_file().sync_all()?;
                    ensure!(
                        gwp::file_hash_with(tmp.path(), |_| check(&cancel))? == entry.sha256,
                        "Повреждён файл модуля."
                    );
                    tmp.persist(file)?;
                }
                continue;
            }
            if name.ends_with(".lua") {
                if full {
                    vfs.copy_to_with(name, &mut std::io::sink(), report)?;
                }
                continue;
            }
            install_bytes += entry.size;
            next.files.insert(name.to_string(), entry.sha256.clone());
            if old.files.get(*name) == Some(&entry.sha256)
                && verified_file(
                    &layout.addon().join(name),
                    entry.size,
                    &entry.sha256,
                    report,
                )?
            {
                reusable.insert(name.to_string());
            } else {
                extra += entry.size
            }
        }
        let swap = next.files != old.files || reusable.len() != next.files.len();
        let staged = if swap {
            require_space(fs2::available_space(&layout.game)?, extra)?;
            let (tx, stage) = layout.stage(&next.transaction)?;
            let mut install = FileProgress::new("install", install_bytes, &notify, &cancel);
            for name in next.files.keys() {
                check(&cancel)?;
                let entry = all[name.as_str()];
                let mut report = install.file(entry.size);
                let target = safe_join(&stage, name, true)?;
                if reusable.contains(name) {
                    let from = safe_join(&layout.addon(), name, false)?;
                    if fs::hard_link(&from, &target).is_ok() {
                        if verified_file(&target, entry.size, &entry.sha256, &mut report)? {
                            continue;
                        }
                        // The live file changed after inspection. Discard only
                        // our link and rebuild this entry from the signed VFS.
                        fs::remove_file(&target)?;
                    }
                }
                vfs.materialize_with(name, &stage, report)?;
            }
            Some(tx)
        } else {
            None
        };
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
        check(&cancel)?;
        layout.commit(&old, &next, staged, &cancel, None)?;
        db.record(&m.channel, m.generation)?;
        layout.tidy()?;
        // Disabled modules leave the profile only after the new state is durable.
        // If a file is locked, manual cache cleaning can finish the job later.
        for (name, hash) in &old.modules {
            if next.modules.get(name) != Some(hash) && !next.modules.values().any(|v| v == hash) {
                let _ = discard(&layout.objects(), &format!("{hash}.gwp"));
            }
        }
        let kept: BTreeSet<_> = next.components.values().map(|f| &f.asset.sha256).collect();
        for c in old.components.values() {
            if !kept.contains(&c.asset.sha256) {
                let _ = discard(&layout.objects(), &format!("{}.bin", c.asset.sha256));
            }
        }
        notify(progress("ready", 1, 1));
        Ok(m)
    }
}
fn discard(root: &Path, name: &str) -> Result<u64> {
    let path = root.join(name);
    if !path.try_exists()? {
        return Ok(0);
    }
    let file = safe_join(root, name, false)?;
    let bytes = file.metadata()?.len();
    fs::remove_file(file)?;
    Ok(bytes)
}
pub fn module_status(root: &Path, m: &Manifest) -> Result<BTreeMap<String, &'static str>> {
    let path = root.join("profile/garrysmod/.grailwar-platform/active.json");
    let mut status = BTreeMap::new();
    let state = Active::read(&path)?;
    if state.manifest.is_empty() {
        return Ok(status);
    }
    for pkg in &m.packages {
        if pkg.module.is_some() {
            if let Some(installed) = state.modules.get(&pkg.id) {
                let asset = &pkg.parts[0].asset;
                let text = if installed != &asset.sha256 {
                    "Доступно обновление"
                } else if root
                    .join("objects")
                    .join(format!("{installed}.gwp"))
                    .symlink_metadata()
                    .is_ok_and(|v| v.is_file() && !link(&v) && v.len() == asset.size)
                {
                    "Установлен"
                } else {
                    "Нужно восстановить"
                };
                status.insert(pkg.id.clone(), text);
            }
            continue;
        }
        let current = pkg
            .files
            .iter()
            .filter_map(|f| {
                state
                    .files
                    .get(&f.path)
                    .or_else(|| state.components.get(&f.path).map(|c| &c.asset.sha256))
                    .map(|h| h == &f.sha256)
            })
            .collect::<Vec<_>>();
        if !current.is_empty() {
            status.insert(
                pkg.id.clone(),
                if current.len() == pkg.files.len() && current.iter().all(|v| *v) {
                    "Установлен"
                } else {
                    "Доступно обновление"
                },
            );
        }
    }
    Ok(status)
}
pub fn cached_version(root: &Path) -> Result<Option<(u64, String)>> {
    let p = root.join("profile/garrysmod/.grailwar-platform/active.json");
    let state = Active::read(&p)?;
    if state.manifest.is_empty()
        || !root
            .join("releases")
            .join(format!("{}.json", state.manifest))
            .is_file()
    {
        return Ok(None);
    }
    Ok(Some((state.generation, state.channel)))
}
pub fn clean(root: &Path, trust: &gw_session::Trust) -> Result<u64> {
    let _lock = exclusive(root)?;
    ensure!(!running()?, "Сначала закройте игру.");
    ensure!(
        !root.join(crate::uninstall::RECEIPT).try_exists()?,
        "Сначала восстановите файлы Steam."
    );
    let paths = crate::engine::profile(root)?;
    let current = paths.current()?;
    let mut keep = BTreeSet::new();
    if !current.manifest.is_empty() {
        let state = &current;
        // Historical packages without module metadata are always retained.
        let manifest = installed_release(root, state, trust)?;
        for c in state.components.values() {
            keep.insert(format!("{}.bin", c.asset.sha256));
        }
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
            freed += discard(&paths.objects(), &name)?;
        }
    }
    let releases = root.join("releases");
    for entry in fs::read_dir(&releases)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(value) = name.to_str() else { continue };
        if value
            .strip_suffix(".json")
            .is_some_and(|id| gwp::is_hash(id) && id != current.manifest)
            && entry.file_type()?.is_file()
            && !link(&entry.path().symlink_metadata()?)
        {
            freed += discard(&releases, value)?;
        }
    }
    paths.tidy()?;
    Ok(freed)
}
fn is_cache_file(hash: &str, ext: &str) -> bool {
    gwp::is_hash(hash) && matches!(ext, "gwp" | "bin" | "gwp.partial" | "bin.partial")
}
#[cfg(test)]
mod tests;
