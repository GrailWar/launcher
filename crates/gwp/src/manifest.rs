use crate::*;
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, Signer};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_MANIFEST: usize = 32 * 1024 * 1024;
pub const MANIFEST_DOMAIN: &[u8] = b"GrailWar manifest v1\0";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Asset {
    pub sha256: String,
    pub size: u64,
    #[serde(default)]
    pub urls: Vec<String>,
}
impl Asset {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            is_hash(&self.sha256)
                && (1..=MAX_PART).contains(&self.size)
                && self.urls.len() <= 8
                && self
                    .urls
                    .iter()
                    .all(|u| u.len() <= 2048 && u.starts_with("https://")),
            "invalid asset"
        );
        Ok(())
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Part {
    pub slot: u32,
    pub generation: u64,
    pub fingerprint: String,
    pub asset: Asset,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub slots: Vec<u32>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Package {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<Module>,
    pub id: String,
    pub title: String,
    pub category: String,
    pub version: u64,
    pub priority: i16,
    pub dependencies: Vec<String>,
    pub signing_key: String,
    pub encryption_key: Option<String>,
    pub files: Vec<Entry>,
    pub parts: Vec<Part>,
}
impl Package {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            valid_id(&self.id)
                && valid_id(&self.category)
                && (1..=128).contains(&self.title.len())
                && self.version > 0
                && self.signing_key.len() == 16
                && self.dependencies.len() <= 128,
            "invalid package {}",
            self.id
        );
        ensure!(
            !self.parts.is_empty()
                && self.parts.len() <= 4096
                && (1..=150000).contains(&self.files.len()),
            "invalid package size"
        );
        if let Some(meta) = &self.module {
            meta.validate(&self.id, &self.category, &self.files)?;
            ensure!(
                self.title == meta.name
                    && self.dependencies == meta.dependencies
                    && self.parts.len() == 1,
                "inconsistent module"
            );
        }
        let mut slots = BTreeSet::new();
        for p in &self.parts {
            p.asset.validate()?;
            ensure!(
                p.generation <= self.version
                    && p.generation > 0
                    && is_hash(&p.fingerprint)
                    && slots.insert(p.slot),
                "invalid part"
            );
        }
        let mut paths = BTreeSet::new();
        let mut used = BTreeSet::new();
        for e in &self.files {
            ensure!(
                e.size <= MAX_FILE
                    && (!e.path.ends_with(".vcs") || shader_size(e.size))
                    && is_hash(&e.sha256)
                    && checked_path(&e.path)? == e.path
                    && paths.insert(&e.path),
                "bad entry {}",
                e.path
            );
            if e.path.ends_with(".lua") {
                client_script(&e.path)?
            } else {
                ensure!(
                    (self.native() && native_path(&e.path)) || asset_allowed(&e.path),
                    "unsupported entry {}",
                    e.path
                )
            }
            ensure!(
                e.slots.len() as u64 == e.size.div_ceil(BLOCK_SIZE as u64).max(1),
                "invalid slot count"
            );
            used.extend(e.slots.iter().copied());
        }
        ensure!(slots == used, "missing or unused slot");
        Ok(())
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ComponentFile {
    pub target: String,
    pub asset: Asset,
    pub original: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Component {
    pub kind: String,
    pub version: String,
    pub builds: Vec<String>,
    pub files: Vec<ComponentFile>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema: u16,
    pub channel: String,
    pub generation: u64,
    pub min_launcher: String,
    pub runtime: String,
    pub packages: Vec<Package>,
    #[serde(default)]
    pub components: Vec<Component>,
}
impl Manifest {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.schema == VERSION
                && matches!(
                    self.channel.as_str(),
                    "production" | "testing" | "development"
                )
                && self.generation > 0,
            "invalid manifest identity"
        );
        ensure!(
            !self.runtime.is_empty()
                && !self.min_launcher.is_empty()
                && self.packages.len() <= 256
                && !self.packages.is_empty(),
            "invalid manifest"
        );
        let mut ids = BTreeSet::new();
        let mut paths = BTreeSet::new();
        let mut files = BTreeSet::new();
        let mut directories = BTreeSet::new();
        let mut native = BTreeSet::new();
        let (mut parts, mut blocks) = (0, 0);
        for p in &self.packages {
            p.validate()?;
            ensure!(ids.insert(&p.id), "duplicate package");
            parts += p.parts.len();
            if let Some(meta) = &p.module {
                directories.extend(meta.directories.iter().cloned());
            }
            for f in &p.files {
                blocks += f.slots.len();
                ensure!(parts <= 1024 && blocks <= 300000, "manifest exceeds limits");
                ensure!(
                    !p.native() || native.insert(&f.path),
                    "native file conflict"
                );
                files.insert(f.path.as_str());
                ensure!(
                    paths.insert((&f.path, p.priority)),
                    "same priority conflict: {}",
                    f.path
                );
                if self.channel == "production" && f.path.ends_with(".lua") {
                    ensure!(
                        p.encryption_key.is_some(),
                        "production scripts must be encrypted"
                    )
                }
            }
        }
        validate_layout(files, &directories.into_iter().collect::<Vec<_>>())?;
        let mut ready = BTreeSet::new();
        while ready.len() < ids.len() {
            let before = ready.len();
            for p in &self.packages {
                if p.dependencies.iter().all(|d| ready.contains(d)) {
                    ready.insert(&p.id);
                }
            }
            if before == ready.len() {
                bail!("cyclic or missing dependency")
            }
        }
        let mut kinds = BTreeSet::new();
        let mut targets = BTreeSet::new();
        for c in &self.components {
            ensure!(
                matches!(c.kind.as_str(), "runtime" | "dxvk" | "cef")
                    && kinds.insert(&c.kind)
                    && !c.version.is_empty()
                    && !c.builds.is_empty()
                    && !c.files.is_empty()
                    && c.files.len() <= 512,
                "invalid component"
            );
            for f in &c.files {
                ensure!(
                    checked_path(&f.target)? == f.target
                        && !native.contains(&f.target)
                        && targets.insert(&f.target)
                        && f.original.as_deref().is_none_or(is_hash),
                    "invalid component path"
                );
                f.asset.validate()?;
            }
        }
        Ok(())
    }
    pub fn resolved(&self) -> BTreeMap<&str, &Entry> {
        let mut packages = self.packages.iter().collect::<Vec<_>>();
        packages.sort_by_key(|p| p.priority);
        let mut out = BTreeMap::new();
        for p in packages {
            for f in &p.files {
                out.insert(f.path.as_str(), f);
            }
        }
        out
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub payload: String,
    pub key_id: String,
    pub signature: String,
}
impl Envelope {
    pub fn sign(manifest: &Manifest, key: &SigningKey) -> Result<Self> {
        manifest.validate()?;
        let body = serde_json::to_vec(manifest)?;
        ensure!(body.len() <= MAX_MANIFEST, "manifest too large");
        let sig = key.sign(&[MANIFEST_DOMAIN, &body].concat());
        Ok(Self {
            payload: STANDARD.encode(body),
            key_id: key_id(key.verifying_key().as_bytes()),
            signature: hex::encode(sig.to_bytes()),
        })
    }
    pub fn verify(
        &self,
        keys: &[VerifyingKey],
        channel: &str,
        min_generation: u64,
    ) -> Result<Manifest> {
        let body = self.verified_payload(keys, MANIFEST_DOMAIN, MAX_MANIFEST)?;
        let m: Manifest = serde_json::from_slice(&body)?;
        ensure!(
            m.channel == channel && m.generation >= min_generation,
            "wrong channel or replayed manifest"
        );
        m.validate()?;
        Ok(m)
    }

    pub fn verified_payload(
        &self,
        keys: &[VerifyingKey],
        domain: &[u8],
        max: usize,
    ) -> Result<Vec<u8>> {
        let key = keys
            .iter()
            .find(|k| key_id(k.as_bytes()) == self.key_id)
            .context("untrusted signing key")?;
        ensure!(
            max <= MAX_MANIFEST
                && self.payload.len() <= max.div_ceil(3) * 4
                && self.signature.len() == 128,
            "invalid envelope"
        );
        let body = STANDARD.decode(&self.payload)?;
        ensure!(body.len() <= max, "signed document too large");
        key.verify_strict(
            &[domain, &body].concat(),
            &Signature::from_slice(&hex::decode(&self.signature)?)?,
        )?;
        Ok(body)
    }
}
#[derive(Default, Debug, Serialize, Deserialize, PartialEq)]
pub struct Diff {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub changed: Vec<String>,
    pub unchanged: usize,
}
pub fn diff(old: &[Entry], new: &[Entry]) -> Diff {
    let mut left = old
        .iter()
        .map(|e| (e.path.clone(), &e.sha256))
        .collect::<BTreeMap<_, _>>();
    let mut d = Diff::default();
    for f in new {
        match left.remove(&f.path) {
            None => d.added.push(f.path.clone()),
            Some(h) if *h != f.sha256 => d.changed.push(f.path.clone()),
            _ => d.unchanged += 1,
        }
    }
    d.removed = left.into_keys().collect();
    d
}
