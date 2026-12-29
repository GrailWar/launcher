use crate::{
    activation::{Active, Layout},
    api::{Api, Bootstrap, Server},
    catalog::{LEGACY_PROJECT, VerifiedBuild},
    download::{Limits, Reporter, progress, require_space},
    graphics::{Graphics, Selected, select},
    identity::random_id,
    metadata::Metadata,
    objects::{self, InstallPlan},
    projects,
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
impl Installed {
    pub fn project(&self) -> &str {
        &self.selection.project_id
    }
    pub fn build_id(&self) -> &str {
        &self.selection.build_id
    }
}

/// Keep the signed payload digest and the same selection for keys, admission
/// and Runtime. The large base64 envelope stays on disk during the game.
pub(crate) struct Selection {
    payload_hash: String,
    pub(crate) modules: Option<Vec<String>>,
    project_id: String,
    build_id: String,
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
        let payload_hash = digest(STANDARD.decode(&env.payload)?);
        Ok(Self {
            project_id: LEGACY_PROJECT.into(),
            build_id: payload_hash.clone(),
            payload_hash,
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
        if self.project_id != LEGACY_PROJECT {
            body["build_id"] = serde_json::json!(self.build_id);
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
        let guard = crate::gmod::LibraryLock::acquire(&self.game.directory)?;
        self.prepare(LEGACY_PROJECT, None, None, &guard).await
    }
    pub async fn recheck(&self, menu: &crate::standby::Menu) -> Result<Installed> {
        self.prepare(LEGACY_PROJECT, None, Some(menu), &menu.lease)
            .await
    }
    pub(crate) async fn prepare(
        &self,
        project: &str,
        verified: Option<VerifiedBuild>,
        menu: Option<&crate::standby::Menu>,
        lease: &crate::gmod::LibraryLock,
    ) -> Result<Installed> {
        ensure!(
            projects::valid_project(project)
                && match &verified {
                    Some(b) =>
                        b.project() == project
                            && project != LEGACY_PROJECT
                            && b.manifest().channel == self.server.channel
                            && b.manifest().generation == self.server.generation
                            && b.assignment
                                .constraints
                                .gmod_builds
                                .contains(&self.game.build),
                    None => project == LEGACY_PROJECT,
                },
            "Проект, сборка или версия игры изменились."
        );
        check(&self.cancel)?;
        lease.validate(&self.game.directory)?;
        let _lock = exclusive(self.root)?;
        let layout = if let Some(menu) = menu {
            menu.validate(self.game, self.api, self.server, project)?;
            ensure!(
                crate::uninstall::project_owner(self.root)?.as_deref() == Some(project),
                "Изменился владелец установки."
            );
            Layout::in_use(&self.game.directory, self.root)?
        } else {
            ensure!(!running()?, "Закройте игру перед обновлением.");
            if self.root.join(crate::uninstall::RECEIPT).try_exists()? {
                crate::uninstall::remove_game_files_under(self.root, &self.api.trust, Some(lease))?;
            }
            projects::recover(self.root)?;
            let layout = projects::profile(self.root, project)?;
            // Recovery has completed. Reclaim staging left by a process exit
            // before a journal was written, even on a subsequent fast launch.
            layout.tidy()?;
            layout
        };
        let mut old = layout.current()?;
        layout.check_unknown(&old)?;
        let channel = &self.server.channel;
        let cached = if self.full || verified.is_some() {
            None
        } else {
            cached_manifest(&layout, &old, self.api, self.server).ok()
        };
        let fast = cached.is_some()
            || !self.full
                && verified
                    .as_ref()
                    .is_some_and(|b| b.assignment.runtime_envelope_sha256 == old.manifest);
        if let Some(menu) = menu {
            ensure!(
                fast && menu.manifest() == old.manifest,
                "Выпуск изменился. Закройте GMod и обновите клиент."
            );
        }
        let (env, mut m, raw, assignment) = if let Some(build) = verified {
            (
                serde_json::from_slice::<Envelope>(&build.raw)?,
                build.manifest,
                build.raw,
                Some(build.assignment),
            )
        } else {
            let (env, m) = match cached {
                Some(pair) => pair,
                None => self
                    .api
                    .manifest(channel)
                    .await?
                    .context("Для выбранного канала ещё нет выпуска.")?,
            };
            let raw = serde_json::to_vec(&env)?;
            (env, m, raw, None)
        };
        ensure!(
            Version::parse(VERSION)? >= Version::parse(&m.min_launcher)?,
            "Обновите GrailWar Launcher."
        );
        let metadata = if menu.is_some() && project != LEGACY_PROJECT {
            let dir =
                projects::base(self.root, project)?.context("Нет подготовленной установки.")?;
            Metadata::open(dir.parent().context("Нет профиля.")?)?
        } else {
            Metadata::open(layout.metadata_root())?
        };
        let floor = metadata.floor(channel)?;
        drop(metadata);
        ensure!(
            m.generation >= floor
                && m.generation >= self.server.generation
                && (old.channel != *channel || m.generation >= old.generation),
            "Получена устаревшая версия."
        );
        let mut selection =
            Selection::resolve(&mut m, &env, &self.graphics.modules, &self.game.build)?;
        let refs = if let Some(a) = assignment {
            selection.project_id = a.project_id;
            selection.build_id = a.build_id;
            a.catalog_refs
        } else {
            Vec::new()
        };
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
        drop(env);
        let id = digest(&raw);
        if old.channel == *channel && m.generation == old.generation {
            ensure!(
                id == old.manifest,
                "Версия манифеста повторно использована."
            )
        }
        let assets = collect_assets(&m, &components);
        let (report, cancel, home) = (self.notify.clone(), self.cancel.clone(), layout.clone());
        let project_id = selection.project_id.clone();
        let build_id = selection.build_id.clone();
        let envelope = id.clone();
        let staging = objects::staging_bytes(&m, &old, &components)?;
        let plan = tokio::task::spawn_blocking(move || {
            InstallPlan::inspect(
                &home,
                &project_id,
                &build_id,
                &envelope,
                assets,
                &refs,
                staging,
                &report,
                &cancel,
            )
        })
        .await??;
        if !plan.missing.is_empty() {
            ensure!(
                menu.is_none(),
                "Повреждены файлы. Закройте GMod для восстановления."
            );
            plan.download(
                &layout,
                self.limits.clone(),
                &self.api.trust.mirrors,
                &self.notify,
                &self.cancel,
            )
            .await?;
        }
        if fast
            && plan.missing.is_empty()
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
                    menu.validate(self.game, self.api, self.server, project)?;
                } else {
                    ensure!(!running()?, "Игра уже запущена.");
                    layout.validate_storage()?;
                    objects::clear_pin(&layout.base)?;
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
        require_space(fs2::available_space(&layout.game)?, staging)?;
        let mut keys = Keys {
            signing,
            ..Keys::default()
        };
        if m.packages.iter().any(|p| p.encryption_key.is_some()) {
            let mut body = selection.request(&m, self.device, &self.game.build);
            let request = if project == LEGACY_PROJECT {
                self.api.post("content")
            } else {
                body["server"] = serde_json::json!(self.server.id);
                self.api.v2(
                    reqwest::Method::POST,
                    &format!("projects/{project}/content"),
                )
            };
            let mut values =
                Zeroizing::new(self.api.json::<Vec<String>>(request.json(&body)).await?);
            for s in values.iter_mut() {
                keys.add_secret(Secret::new(gwp::key32(s)?))
            }
        }
        let updater = Activation {
            layout,
            old,
            manifest: m,
            catalogs: plan.pins.catalogs,
            keys,
            components,
            full: self.full,
            notify: self.notify.clone(),
            cancel: self.cancel.clone(),
        };
        let current = id.clone();
        let manifest = tokio::task::spawn_blocking(move || updater.apply(&current, &raw)).await??;
        let state = projects::state(self.root, project)?;
        ensure!(state.manifest == id, "Установка была изменена.");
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
    catalogs: Vec<String>,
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
            catalogs,
            keys,
            components,
            full,
            notify,
            cancel,
        } = self;
        layout.validate_storage()?;
        let vfs = Vfs::mount(&layout.objects(), &m, &keys, 16)?;
        let db = Metadata::open(layout.metadata_root())?;
        let all = m.resolved();
        let mut next = Active {
            transaction: random_id(),
            manifest: id.into(),
            channel: m.channel.clone(),
            generation: m.generation,
            components,
            modules: module_hashes(&m),
            catalogs,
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
        notify(progress("commit", 0, 0));
        layout.commit(&old, &next, staged, &cancel, None)?;
        db.record(&m.channel, m.generation)?;
        objects::clear_pin(&layout.base)?;
        layout.tidy()?;
        // Disabled modules leave the profile only after the new state is durable.
        // If a file is locked, manual cache cleaning can finish the job later.
        // In the single-profile case keep v1's immediate removal of optional
        // modules. Otherwise only signed, reference-aware GC may free objects.
        if old.manifest == next.manifest
            && crate::projects::installed(&layout.root).is_ok_and(|all| {
                all.len() == 1
                    && all[0].1 == layout.base
                    && !layout
                        .base
                        .join("previous.json")
                        .try_exists()
                        .unwrap_or(true)
            })
        {
            for (name, hash) in &old.modules {
                if next.modules.get(name) != Some(hash) && !next.modules.values().any(|v| v == hash)
                {
                    let _ = discard(&layout.objects(), &format!("{hash}.gwp"));
                }
            }
            let kept: BTreeSet<_> = next.components.values().map(|f| &f.asset.sha256).collect();
            for c in old.components.values() {
                if !kept.contains(&c.asset.sha256) {
                    let _ = discard(&layout.objects(), &format!("{}.bin", c.asset.sha256));
                }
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
    project_module_status(root, crate::catalog::LEGACY_PROJECT, m)
}
pub fn project_module_status(
    root: &Path,
    project: &str,
    m: &Manifest,
) -> Result<BTreeMap<String, &'static str>> {
    let mut status = BTreeMap::new();
    let state = crate::projects::state(root, project)?;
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
    crate::projects::version(root, crate::catalog::LEGACY_PROJECT)
}
pub fn clean(root: &Path, trust: &gw_session::Trust) -> Result<u64> {
    let _lock = exclusive(root)?;
    ensure!(!running()?, "Сначала закройте игру.");
    ensure!(
        !root.join(crate::uninstall::RECEIPT).try_exists()?,
        "Сначала восстановите файлы Steam."
    );
    crate::projects::recover(root)?;
    let objects = gwp::safe_directory(root, "objects")?;
    let releases = gwp::safe_directory(root, "releases")?;
    let mut keep = BTreeSet::new();
    let mut envelopes = BTreeSet::new();
    let mut catalogs: BTreeMap<_, _> = projects::catalog_dirs(root)?
        .into_iter()
        .map(|(id, dir)| (id, (dir, BTreeSet::new())))
        .collect();
    for (id, base) in crate::projects::installed(root)? {
        let layout = crate::projects::profile(root, &id)?;
        layout.tidy()?;
        let mut refs = BTreeSet::new();
        objects::pins(&base)?.retain(&mut keep, &mut envelopes, &mut refs);
        for name in ["active.json", "previous.json"] {
            let state = Active::read(&base.join(name))?;
            if state.manifest.is_empty() {
                continue;
            }
            // Validate every reference before deleting the first file. Retain
            // legacy packages that have no entry in Active.modules as well.
            let manifest = installed_release(root, &state, trust)?;
            envelopes.insert(state.manifest);
            if state.catalogs.is_empty() {
                // Pre-index v2 profiles do not identify their descriptors.
                // Keep the entire project cache until both states have changed.
                catalogs.remove(&id);
            }
            refs.extend(state.catalogs);
            for c in state.components.values() {
                keep.insert(format!("{}.bin", c.asset.sha256));
            }
            for (asset, ext) in collect_assets(&manifest, &state.components) {
                keep.insert(format!("{}.{ext}", asset.sha256));
            }
        }
        if let Some((_, retained)) = catalogs.get_mut(&id) {
            *retained = refs;
        }
    }
    let mut freed = 0;
    for e in fs::read_dir(&objects)? {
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
            freed += discard(&objects, &name)?;
        }
    }
    freed += clean_documents(&releases, &envelopes)?;
    for (id, (dir, keep)) in catalogs {
        projects::validate_catalogs(root, &id, &dir)?;
        freed += clean_documents(&dir, &keep)?;
    }
    Ok(freed)
}
fn clean_documents(dir: &Path, keep: &BTreeSet<String>) -> Result<u64> {
    let mut freed = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(value) = name.to_str() else { continue };
        if value
            .strip_suffix(".json")
            .is_some_and(|id| gwp::is_hash(id) && !keep.contains(id))
            && entry.file_type()?.is_file()
            && !link(&entry.path().symlink_metadata()?)
        {
            freed += discard(dir, value)?;
        }
    }
    Ok(freed)
}
fn is_cache_file(hash: &str, ext: &str) -> bool {
    gwp::is_hash(hash) && matches!(ext, "gwp" | "bin" | "gwp.partial" | "bin.partial")
}
#[cfg(test)]
pub(crate) mod tests;
