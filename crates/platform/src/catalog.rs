//! The unsigned project directory is for navigation only. Installation
//! requires the Web Core signature and the exact GMod envelope it names.
pub use crate::gmod::validate_assignment as validate_gmod_assignment;
use anyhow::{Context, Result, ensure};
use gw_session::{Trust, VERSION};
use gwp::{Envelope, Manifest, digest, is_hash, valid_id};
use semver::Version;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const LEGACY_PROJECT: &str = "grailwar";
pub(crate) const GMOD_ADAPTER_VERSION: u32 = 1;
pub const CONTENT: &str = "https://github.com/GrailWar/content/releases/download/";
pub const ASSIGNMENT_DOMAIN: &[u8] = b"grailwar/assignment/v2\0";
pub const MAX_ASSIGNMENT: usize = 1 << 20;

pub fn channel_valid(s: &str) -> bool {
    matches!(s, "testing" | "development" | "production")
}
pub(crate) fn hex_id(id: &str, len: usize) -> bool {
    id.len() == len
        && id
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
pub fn allowed_gwp(url: &str, package: &str, sha: &str) -> bool {
    if !valid_id(package) || !is_hash(sha) {
        return false;
    }
    let Some((tag, name)) = url.strip_prefix(CONTENT).and_then(|u| u.split_once('/')) else {
        return false;
    };
    (tag == "content" && name == format!("{package}.gwp"))
        || (tag
            .strip_prefix("gw-objects-")
            .is_some_and(|s| hex_id(s, 32))
            && name == format!("{sha}.gwp"))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SourceRef {
    pub source_id: String,
    pub release_id: u64,
    pub asset_id: u64,
}
impl SourceRef {
    pub fn valid(&self) -> bool {
        self.source_id == "github-content"
            && (1..=i64::MAX as u64).contains(&self.release_id)
            && (1..=i64::MAX as u64).contains(&self.asset_id)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogRef {
    pub catalog_id: String,
    pub package_id: String,
    pub key_id: String,
    pub package_key: String,
    pub category: String,
    pub source: SourceRef,
    pub sha256: String,
    pub size: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GmodConstraints {
    pub runtime: String,
    pub gmod_builds: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Assignment {
    schema: u32,
    pub project_id: String,
    adapter_id: String,
    pub channel: String,
    pub generation: u64,
    pub build_id: String,
    min_launcher: String,
    adapter_version: u32,
    pub catalog_refs: Vec<CatalogRef>,
    pub constraints: GmodConstraints,
    pub runtime_envelope_sha256: String,
    pub manifest_sha256: String,
    legacy: bool,
}

// Field order is part of the build ID contract. This descriptor only
// contains validated technical ASCII identifiers and decimal versions.
#[derive(Serialize)]
struct Recipe<'a> {
    schema: u32,
    project_id: &'a str,
    adapter_id: &'a str,
    adapter_version: u32,
    min_launcher: &'a str,
    constraints: &'a GmodConstraints,
    catalog_ids: Vec<&'a str>,
}

/// Digest of the canonical GMod recipe shared with Web Core. Both sequences
/// must be strictly sorted so the same build always has the same identity.
pub fn gmod_build_id(
    project: &str,
    minimum: &str,
    constraints: &GmodConstraints,
    ids: Vec<&str>,
) -> Result<String> {
    let builds = &constraints.gmod_builds;
    ensure!(
        crate::projects::valid_project(project)
            && (1..=256).contains(&ids.len())
            && ids.iter().all(|id| is_hash(id))
            && ids.windows(2).all(|p| p[0] < p[1])
            && (1..=128).contains(&builds.len())
            && builds.iter().all(|s| gwp::valid_build(s))
            && builds.windows(2).all(|p| p[0] < p[1]),
        "Проверьте состав сборки и версии Garry’s Mod."
    );
    crate::gmod::release_version(minimum)?;
    crate::gmod::release_version(&constraints.runtime)?;
    Ok(digest(serde_json::to_vec(&Recipe {
        schema: 2,
        project_id: project,
        adapter_id: "gmod",
        adapter_version: GMOD_ADAPTER_VERSION,
        min_launcher: minimum,
        constraints,
        catalog_ids: ids,
    })?))
}

impl Assignment {
    pub(crate) fn verify(
        env: &Envelope,
        trust: &Trust,
        project: &str,
        channel: &str,
        generation: u64,
    ) -> Result<Self> {
        let body = env
            .verified_payload(&trust.keys()?, ASSIGNMENT_DOMAIN, MAX_ASSIGNMENT)
            .context("Не удалось подтвердить подпись назначения.")?;
        let a: Self = serde_json::from_slice(&body)?;
        ensure!(
            a.schema == 2
                && a.adapter_id == "gmod"
                && a.adapter_version == GMOD_ADAPTER_VERSION
                && a.project_id == project
                && crate::projects::valid_project(project)
                && a.channel == channel
                && channel_valid(channel)
                && generation > 0
                && generation <= i64::MAX as u64
                && generation == a.generation
                && a.legacy == (project == LEGACY_PROJECT)
                && is_hash(&a.build_id)
                && is_hash(&a.runtime_envelope_sha256)
                && is_hash(&a.manifest_sha256),
            "Назначение не соответствует выбранному проекту, каналу или поколению."
        );
        ensure!(
            Version::parse(VERSION)? >= Version::parse(&a.min_launcher)?,
            "Обновите GrailWar Launcher."
        );
        Version::parse(&a.constraints.runtime)?;
        let builds = &a.constraints.gmod_builds;
        ensure!(
            (1..=128).contains(&builds.len()) && builds.iter().all(|s| gwp::valid_build(s)),
            "Неверные требования к Garry’s Mod."
        );
        if a.legacy {
            ensure!(
                a.catalog_refs.is_empty() && a.build_id == a.manifest_sha256,
                "Некорректный выпуск v1."
            );
            return Ok(a);
        }
        ensure!(
            (1..=256).contains(&a.catalog_refs.len()) && builds.windows(2).all(|p| p[0] < p[1]),
            "Неверный состав выпуска."
        );
        let keys = trust
            .trusted_packagers()?
            .iter()
            .map(|k| gwp::key_id(k.as_bytes()))
            .collect::<BTreeSet<_>>();
        let mut packages = BTreeSet::new();
        let mut ids = Vec::new();
        for r in &a.catalog_refs {
            ensure!(
                valid_id(&r.package_id)
                    && packages.insert(&r.package_id)
                    && is_hash(&r.catalog_id)
                    && is_hash(&r.sha256)
                    && (81..=gwp::MAX_PART).contains(&r.size)
                    && r.source.valid()
                    && keys.contains(&r.key_id)
                    && keys.contains(&r.package_key)
                    && matches!(r.category.as_str(), "resources" | "native"),
                "Неверный объект или неизвестный подписант модуля."
            );
            ids.push(r.catalog_id.as_str());
        }
        ensure!(
            gmod_build_id(project, &a.min_launcher, &a.constraints, ids)? == a.build_id,
            "Изменён состав сборки."
        );
        Ok(a)
    }

    pub(crate) fn bind(self, trust: &Trust, raw: Vec<u8>) -> Result<VerifiedBuild> {
        ensure!(
            raw.len() <= 2 * gwp::MAX_MANIFEST && digest(&raw) == self.runtime_envelope_sha256,
            "Отпечаток конверта не совпадает."
        );
        let env: Envelope = serde_json::from_slice(&raw)?;
        let m = env.verify(&trust.keys()?, &self.channel, self.generation)?;
        ensure!(
            m.generation == self.generation
                && m.runtime == self.constraints.runtime
                && m.min_launcher == self.min_launcher
                && env.payload_hash()? == self.manifest_sha256,
            "Манифест другого выпуска."
        );
        trust.package_keys(&m)?;
        if !self.legacy {
            validate_gmod_assignment(&m, &self.constraints.gmod_builds)?;
            ensure!(
                m.packages.len() == self.catalog_refs.len(),
                "Проверьте Runtime и состав сборки."
            );
            for (p, r) in m.packages.iter().zip(&self.catalog_refs) {
                ensure!(
                    p.module.is_some()
                        && p.id == r.package_id
                        && p.category == r.category
                        && p.signing_key == r.package_key
                        && p.parts.len() == 1
                        && p.priority == 0,
                    "Пакет не соответствует назначению."
                );
                let asset = &p.parts[0].asset;
                ensure!(
                    asset.sha256 == r.sha256
                        && asset.size == r.size
                        && asset.urls.len() == 1
                        && allowed_gwp(&asset.urls[0], &p.id, &r.sha256),
                    "Недоверенный адрес объекта."
                );
            }
        } else {
            for p in m.packages.iter().filter(|p| p.module.is_some()) {
                ensure!(
                    p.parts.len() == 1
                        && p.parts[0].asset.urls == [format!("{CONTENT}content/{}.gwp", p.id)],
                    "Неизвестный источник v1."
                );
            }
        }
        Ok(VerifiedBuild {
            assignment: self,
            raw,
            manifest: m,
        })
    }
}

pub struct VerifiedBuild {
    pub(crate) assignment: Assignment,
    pub(crate) raw: Vec<u8>,
    pub(crate) manifest: Manifest,
}
impl VerifiedBuild {
    pub fn id(&self) -> &str {
        &self.assignment.build_id
    }
    pub fn project(&self) -> &str {
        &self.assignment.project_id
    }
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }
    pub fn runtime_bytes(&self) -> &[u8] {
        &self.raw
    }
    pub(crate) fn check_catalog(&self, trust: &Trust, i: usize, env: &Envelope) -> Result<()> {
        let r = self
            .assignment
            .catalog_refs
            .get(i)
            .context("Лишний каталог.")?;
        let p = &self.manifest.packages[i];
        let part = &p.parts[0];
        let (c, x) =
            env.verify_catalog(&trust.trusted_packagers()?, self.project(), &r.catalog_id)?;
        let cat = x.catalog.context("Нет индекса модуля.")?;
        ensure!(
            c.key_id == r.key_id
                && c.sha256 == r.sha256
                && c.size == r.size
                && c.index_sha256 == part.fingerprint
                && x.package == p.id
                && x.generation == p.version
                && x.generation == part.generation
                && x.slot == part.slot
                && x.category == p.category
                && x.signing_key == p.signing_key
                && x.encryption_key == p.encryption_key
                && Some(&cat.module) == p.module.as_ref()
                && cat.files == p.files,
            "Каталог и манифест содержат разные данные."
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gwp::SigningKey;

    #[test]
    #[ignore = "Go to Rust contract, generated in shared/test-catalog.ps1"]
    fn web_assignment_vector() -> Result<()> {
        #[derive(Deserialize)]
        struct Case {
            name: String,
            allowed: bool,
            builds: Vec<String>,
            manifest: Manifest,
        }
        #[derive(Deserialize)]
        struct Policy {
            adapter_version: u32,
            cases: Vec<Case>,
        }
        #[derive(Deserialize)]
        struct Vector {
            assignment: Envelope,
            runtime: String,
            catalog: Envelope,
        }
        let path = std::path::PathBuf::from(std::env::var_os("GW_TEST_CATALOG_DIR").unwrap())
            .join("assignment.json");
        let policy: Policy =
            serde_json::from_slice(&std::fs::read(path.with_file_name("gmod-policy.cases"))?)?;
        assert_eq!(policy.adapter_version, GMOD_ADAPTER_VERSION);
        assert!(!policy.cases.is_empty());
        for case in policy.cases {
            let result = case
                .manifest
                .validate()
                .and_then(|_| validate_gmod_assignment(&case.manifest, &case.builds));
            assert_eq!(result.is_ok(), case.allowed, "{}: {result:?}", case.name);
        }
        let vector: Vector = serde_json::from_slice(&std::fs::read(path)?)?;
        let public = |v| hex::encode(SigningKey::from_bytes(&[v; 32]).verifying_key().as_bytes());
        let mut trust = Trust::load()?;
        trust.manifest_keys = vec![public(9)];
        trust.package_keys = vec![public(7)];
        let verify = |id: &str, ch: &str, generation: u64| {
            Assignment::verify(&vector.assignment, &trust, id, ch, generation)
        };
        assert!(verify("other", "testing", 7).is_err());
        assert!(verify("demo-world", "production", 7).is_err());
        assert!(verify("demo-world", "testing", 6).is_err());
        assert!(verify("demo-world", "testing", 8).is_err());
        let a = verify("demo-world", "testing", 7)?;
        let raw = vector.runtime.into_bytes();
        let mut other = raw.clone();
        other.push(b' ');
        assert!(a.clone().bind(&trust, other).is_err());
        let b = a.bind(&trust, raw)?;
        b.check_catalog(&trust, 0, &vector.catalog)?;
        assert_eq!(b.manifest.packages[0].id, "runtime");
        let mut broken = vector.catalog;
        broken.payload.push('A');
        assert!(b.check_catalog(&trust, 0, &broken).is_err());
        Ok(())
    }

    #[test]
    fn immutable_object_urls_are_exact() {
        let sha = gwp::digest(b"asset");
        let tag = format!("gw-objects-{}", "ab".repeat(16));
        let good = format!("{CONTENT}{tag}/{sha}.gwp");
        assert!(allowed_gwp(&good, "core", &sha));
        assert!(allowed_gwp(
            &format!("{CONTENT}content/core.gwp"),
            "core",
            &sha
        ));
        for bad in [
            format!("{good}?token=test"),
            good.replace("GrailWar", "other"),
            good.replace(&sha, &gwp::digest(b"different")),
            good.replace(&tag, "content"),
            good.replace(&tag, "gw-objects-abc"),
            good.replace("https:", "http:"),
        ] {
            assert!(!allowed_gwp(&bad, "core", &sha));
        }
    }
}
