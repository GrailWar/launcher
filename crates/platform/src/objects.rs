//! Plan and verify cache reuse under the update lock. Only signed releases
//! can construct transport objects; an IPC request cannot supply a URL.
use crate::{
    activation::{Active, Layout},
    catalog::{CatalogRef, LEGACY_PROJECT},
    download::{Downloader, Limits, Reporter, require_space},
    graphics::Selected,
    install::{FileProgress, check, verified_file},
};
use anyhow::{Context, Result, ensure};
use gwp::{Asset, Manifest, is_hash, link, safe_join};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::ErrorKind,
    path::Path,
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Gwp,
    Bin,
}
impl Kind {
    fn extension(self) -> &'static str {
        match self {
            Self::Gwp => "gwp",
            Self::Bin => "bin",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ObjectRef {
    pub sha256: String,
    pub size: u64,
    pub source_id: String,
    pub asset_id: Option<u64>,
    pub kind: Kind,
    #[serde(skip)]
    urls: Vec<String>,
}
#[derive(Debug, Serialize)]
pub struct InstallPlan {
    pub project_id: String,
    pub build_id: String,
    pub missing: Vec<ObjectRef>,
    pub required_bytes: u64,
    #[serde(skip)]
    pub(crate) pins: Pins,
}

const RESUME: &str = "resume.json";
const MAX_PINS: usize = 4096;

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pins {
    pub objects: Vec<(String, Kind)>,
    pub manifest: String,
    pub catalogs: Vec<String>,
}

pub(crate) fn valid_catalogs(ids: &[String]) -> bool {
    ids.len() <= 256 && ids.iter().all(|id| is_hash(id)) && ids.windows(2).all(|p| p[0] < p[1])
}

fn add(value: &mut u64, extra: u64) -> Result<()> {
    *value = value
        .checked_add(extra)
        .context("Слишком большой объём установки.")?;
    Ok(())
}

pub(crate) fn staging_bytes(m: &Manifest, old: &Active, native: &Selected) -> Result<u64> {
    // Installed files and backups already occupy space. Reserve additional
    // space for changed payloads, native cache entries and the staging copy.
    let mut total = 0;
    for (name, file) in m.resolved() {
        if let Some(component) = native.get(name) {
            if old.components.get(name) != Some(component) {
                add(&mut total, file.size)?;
                add(&mut total, file.size)?;
            }
        } else if !name.ends_with(".lua") && old.files.get(name) != Some(&file.sha256) {
            add(&mut total, file.size)?;
        }
    }
    for (name, file) in native {
        if !file.asset.urls.is_empty() && old.components.get(name) != Some(file) {
            add(&mut total, file.asset.size)?;
        }
    }
    Ok(total)
}

impl InstallPlan {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn inspect(
        layout: &Layout,
        project: &str,
        build_id: &str,
        envelope: &str,
        assets: Vec<(Asset, String)>,
        refs: &[CatalogRef],
        staging: u64,
        report: &Reporter,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        ensure!(
            is_hash(build_id) && is_hash(envelope) && crate::projects::valid_project(project),
            "Неверная сборка."
        );
        let mut unique = BTreeMap::new();
        let mut total = 0;
        for (asset, ext) in assets {
            asset.validate()?;
            let kind = match ext.as_str() {
                "gwp" => Kind::Gwp,
                "bin" => Kind::Bin,
                _ => anyhow::bail!("Неизвестный тип объекта."),
            };
            let (source_id, asset_id) = if project == LEGACY_PROJECT {
                ("signed-v1".to_string(), None)
            } else {
                let r = refs
                    .iter()
                    .find(|r| r.sha256 == asset.sha256)
                    .context("Отсутствует подписанный объект.")?;
                ensure!(
                    kind == Kind::Gwp
                        && r.size == asset.size
                        && r.source.valid()
                        && asset.urls.len() == 1
                        && crate::catalog::allowed_gwp(
                            &asset.urls[0],
                            &r.package_id,
                            &asset.sha256
                        ),
                    "Неверный источник объекта."
                );
                (r.source.source_id.clone(), Some(r.source.asset_id))
            };
            let item = ObjectRef {
                sha256: asset.sha256.clone(),
                size: asset.size,
                source_id,
                asset_id,
                kind,
                urls: asset.urls,
            };
            if let Some(previous) = unique.insert(asset.sha256, item) {
                ensure!(
                    previous.kind == kind && previous.size == asset.size,
                    "Противоречивое описание объекта."
                );
            } else {
                add(&mut total, asset.size)?;
            }
        }
        ensure!(unique.len() <= MAX_PINS, "Слишком много объектов.");
        let mut meter = FileProgress::new("verify", total, report, cancel);
        let mut required_bytes = staging;
        let mut missing = Vec::new();
        let mut pins = Pins {
            manifest: envelope.into(),
            catalogs: refs.iter().map(|r| r.catalog_id.clone()).collect(),
            objects: Vec::with_capacity(unique.len()),
        };
        ensure!(
            valid_catalogs(&pins.catalogs)
                && pins.catalogs.is_empty() == (project == LEGACY_PROJECT),
            "Неверные ссылки на каталоги."
        );
        let objects = layout.objects();
        for item in unique.into_values() {
            check(cancel)?;
            let name = format!("{}.{}", item.sha256, item.kind.extension());
            pins.objects.push((item.sha256.clone(), item.kind));
            let path = safe_join(&objects, &name, true)?;
            if !verified_file(&path, item.size, &item.sha256, meter.file(item.size))? {
                let partial = safe_join(&objects, &format!("{name}.partial"), true)?;
                let have = match partial.symlink_metadata() {
                    Ok(m) if m.is_file() && !link(&m) && m.len() <= item.size => m.len(),
                    Ok(_) => 0,
                    Err(e) if e.kind() == ErrorKind::NotFound => 0,
                    Err(e) => return Err(e.into()),
                };
                add(&mut required_bytes, item.size - have)?;
                missing.push(item);
            }
        }
        Ok(Self {
            project_id: project.into(),
            build_id: build_id.into(),
            missing,
            required_bytes,
            pins,
        })
    }
    fn pin(&self, layout: &Layout) -> Result<()> {
        crate::projects::validate_profile(&layout.root, &self.project_id, &layout.game)?;
        layout.validate_storage()?;
        // The v1 Launcher also reads this journal. Only v2 projects have
        // cached metadata before the first activation.
        let data = if self.project_id == LEGACY_PROJECT {
            serde_json::to_vec(&self.pins.objects)?
        } else {
            serde_json::to_vec(&self.pins)?
        };
        gw_session::atomic(&layout.base.join(RESUME), &data)
    }
    pub(crate) async fn download(
        &self,
        layout: &Layout,
        limits: Limits,
        mirrors: &[String],
        report: &Reporter,
        cancel: &CancellationToken,
    ) -> Result<()> {
        check(cancel)?;
        require_space(fs2::available_space(&layout.game)?, self.required_bytes)?;
        self.pin(layout)?;
        let jobs = self
            .missing
            .iter()
            .map(|o| {
                (
                    Asset {
                        size: o.size,
                        sha256: o.sha256.clone(),
                        urls: o.urls.clone(),
                    },
                    o.kind.extension().to_owned(),
                )
            })
            .collect::<Vec<_>>();
        let hosts = if self.project_id == LEGACY_PROJECT {
            mirrors
        } else {
            &[]
        };
        Downloader::new(
            &layout.objects(),
            limits,
            hosts,
            report.clone(),
            cancel.clone(),
        )?
        .fetch(&jobs)
        .await
    }
}

pub(crate) fn pins(base: &Path) -> Result<Pins> {
    let path = base.join(RESUME);
    let m = match path.symlink_metadata() {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Pins::default()),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        m.is_file() && !link(&m) && m.len() <= 512 << 10,
        "Неверный журнал загрузки."
    );
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Journal {
        Legacy(Vec<(String, Kind)>),
        Project(Pins),
    }
    let pins = match serde_json::from_slice(&fs::read(path)?)? {
        Journal::Legacy(objects) => Pins {
            objects,
            ..Default::default()
        },
        Journal::Project(p) => {
            ensure!(
                is_hash(&p.manifest) && !p.catalogs.is_empty() && valid_catalogs(&p.catalogs),
                "Неверный выпуск в журнале загрузки."
            );
            p
        }
    };
    ensure!(
        pins.objects.len() <= MAX_PINS && pins.objects.iter().all(|(sha, _)| is_hash(sha)),
        "Неверный список закреплённых объектов."
    );
    Ok(pins)
}

impl Pins {
    pub fn retain(
        self,
        keep: &mut BTreeSet<String>,
        releases: &mut BTreeSet<String>,
        catalogs: &mut BTreeSet<String>,
    ) {
        for (sha, kind) in self.objects {
            let name = format!("{sha}.{}", kind.extension());
            keep.insert(format!("{name}.partial"));
            keep.insert(name);
        }
        if !self.manifest.is_empty() {
            releases.insert(self.manifest);
            catalogs.extend(self.catalogs);
        }
    }
}
pub(crate) fn clear_pin(base: &Path) -> Result<()> {
    let path = base.join(RESUME);
    match path.symlink_metadata() {
        Ok(m) => {
            ensure!(m.is_file() && !link(&m), "Неверный журнал загрузки.");
            fs::remove_file(path)?;
        }
        Err(e) if e.kind() == ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::Limits;

    #[tokio::test]
    async fn pin_survives_cancel_and_cleanup() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let layout = crate::projects::profile(tmp.path(), "amber")?;
        let sha = gwp::digest(b"game");
        let a = Asset {
            sha256: sha.clone(),
            size: 4,
            urls: vec![
                "https://github.com/GrailWar/content/releases/download/content/map.gwp".into(),
            ],
        };
        let partial = layout.objects().join(format!("{sha}.gwp.partial"));
        std::fs::write(&partial, b"ga")?;
        let report: Reporter = std::sync::Arc::new(|_| {});
        let stop = CancellationToken::new();
        let plan = InstallPlan::inspect(
            &layout,
            "grailwar",
            &gwp::digest("v1"),
            &gwp::digest("envelope"),
            vec![(a, "gwp".into())],
            &[],
            6,
            &report,
            &stop,
        )?;
        assert_eq!(plan.required_bytes, 8);
        assert_eq!(plan.missing.len(), 1);
        assert!(
            plan.download(&layout, Limits::default(), &[], &report, &stop)
                .await
                .is_err()
        );
        let layout = crate::projects::profile(tmp.path(), "grailwar")?;
        stop.cancel();
        assert!(
            plan.download(&layout, Limits::default(), &[], &report, &stop)
                .await
                .is_err()
        );
        plan.pin(&layout)?;
        let legacy: Vec<(String, Kind)> =
            serde_json::from_slice(&fs::read(layout.base.join(RESUME))?)?;
        assert_eq!(legacy, [(sha, Kind::Gwp)]);
        crate::install::clean(tmp.path(), &gw_session::Trust::load()?)?;
        assert_eq!(std::fs::read(&partial)?, b"ga");
        clear_pin(&layout.base)?;
        crate::install::clean(tmp.path(), &gw_session::Trust::load()?)?;
        assert!(!partial.exists());
        Ok(())
    }

    #[test]
    fn interrupted_project_download_retains_its_catalogs_and_runtime() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let layout = crate::projects::profile(root, "amber")?;
        let trust = gw_session::Trust::load()?;
        let sha = gwp::digest("module");
        let catalog = gwp::digest("catalog");
        let envelope = gwp::digest("envelope");
        let plan = InstallPlan {
            project_id: "amber".into(),
            build_id: gwp::digest("build"),
            missing: vec![],
            required_bytes: 0,
            pins: Pins {
                objects: vec![(sha.clone(), Kind::Gwp)],
                catalogs: vec![catalog.clone()],
                manifest: envelope.clone(),
            },
        };
        let partial = layout.objects().join(format!("{sha}.gwp.partial"));
        let manifest = root.join(format!("releases/{envelope}.json"));
        let dir = gwp::safe_directory(root, "projects/amber/catalogs")?;
        let descriptor = dir.join(format!("{catalog}.json"));
        let orphan = dir.join(format!("{}.json", gwp::digest("old")));
        for path in [&partial, &manifest, &descriptor, &orphan] {
            fs::write(path, b"test")?;
        }
        plan.pin(&layout)?;
        assert!(crate::projects::resumable(root, "amber")?);
        assert_eq!(crate::install::clean(root, &trust)?, 4);
        assert!(!orphan.exists() && manifest.exists() && descriptor.exists() && partial.exists());
        let mut invalid = serde_json::to_value(&plan.pins)?;
        for wrong in [
            vec![],
            vec!["x".into()],
            vec![catalog.clone(), catalog.clone()],
        ] {
            invalid["catalogs"] = serde_json::json!(wrong);
            fs::write(layout.base.join(RESUME), serde_json::to_vec(&invalid)?)?;
            assert!(crate::install::clean(root, &trust).is_err());
        }
        clear_pin(&layout.base)?;
        assert!(!crate::projects::resumable(root, "amber")?);
        assert_eq!(crate::install::clean(root, &trust)?, 12);
        assert!(!manifest.exists() && !descriptor.exists() && !partial.exists());
        Ok(())
    }
}
