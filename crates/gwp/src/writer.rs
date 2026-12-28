use crate::*;
use anyhow::{Context, Result, anyhow, bail, ensure};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use globset::{GlobBuilder, GlobSetBuilder};
use rand::{RngCore, rngs::OsRng};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use tempfile::NamedTempFile;

#[derive(Clone, Debug)]
pub struct Source {
    pub name: String,
    pub disk: PathBuf,
}
#[derive(Default, Debug)]
pub struct Selection {
    pub sources: Vec<Source>,
    pub excluded: Vec<String>,
}
pub fn scan_assets(root: &Path, ignore: &[String]) -> Result<Selection> {
    let mut patterns = GlobSetBuilder::new();
    ensure!(ignore.len() <= 256, "too many exclusions");
    for i in ignore {
        ensure!(i.len() <= 256, "exclusion too long");
        patterns.add(GlobBuilder::new(i).case_insensitive(true).build()?);
    }
    let patterns = patterns.build()?;
    ensure!(
        !link(&root.symlink_metadata()?) && root.is_dir(),
        "invalid input directory"
    );
    let mut out = Selection::default();
    for entry in walkdir::WalkDir::new(root)
        .max_open(16)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || !e.file_name().to_string_lossy().starts_with('.'))
    {
        let entry = entry?;
        let file = entry.path();
        ensure!(
            !link(&file.symlink_metadata()?) && entry.depth() < 64,
            "unsafe input {}",
            file.display()
        );
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = file.strip_prefix(root)?.to_str().context("non-UTF8 path")?;
        let name = checked_path(rel)?;
        if patterns.is_match(&name)
            || !asset_allowed(&name)
            || [
                "secret",
                "password",
                "credential",
                "token",
                "webhook",
                "private",
                "server.cfg",
                "backup/",
                "node_modules/",
                "thumbs.db",
                "~",
            ]
            .iter()
            .any(|s| name.contains(s))
        {
            out.excluded.push(name);
        } else {
            out.sources.push(Source {
                name,
                disk: file.to_owned(),
            });
        }
        ensure!(
            out.sources.len() + out.excluded.len() <= 200000,
            "too many files"
        );
    }
    out.sources.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Options {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<Module>,
    pub compression: i32,
    pub id: String,
    pub title: String,
    pub category: String,
    pub version: u64,
    pub priority: i16,
    pub dependencies: Vec<String>,
    pub part_mib: u32,
    pub threads: usize,
    pub full: bool,
    pub io_mib_s: u64,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            module: None,
            compression: 3,
            id: "core".into(),
            title: "Core".into(),
            category: "core".into(),
            version: 1,
            priority: 0,
            dependencies: vec![],
            part_mib: 320,
            threads: 2,
            full: false,
            io_mib_s: 0,
        }
    }
}
#[derive(Debug, Clone)]
pub struct InFile {
    /// Inspection result. To change the virtual name or content, inspect the source again.
    pub meta: Entry,
    inspected: [u8; 32],
    disk: PathBuf,
    modified: SystemTime,
    blocks: Vec<String>,
}
impl InFile {
    // Keep the public Entry API, but bind the path (including JSON policy), size
    // and whole-file hash to the private block list before planning any writes.
    fn identity(meta: &Entry) -> [u8; 32] {
        Sha256::new()
            .chain_update(meta.size.to_le_bytes())
            .chain_update(meta.path.as_bytes())
            .chain_update([0])
            .chain_update(meta.sha256.as_bytes())
            .finalize()
            .into()
    }

    /// Path read by `inspect`, independent of the virtual name in the catalog.
    pub fn source(&self) -> &Path {
        &self.disk
    }
}
/// Shared budget across the whole read pool. Reserving bytes before a read also
/// bounds burstiness with many files and weak disks.
struct ReadBudget {
    next: std::sync::Mutex<std::time::Instant>,
    limit: u64,
}
impl ReadBudget {
    fn wait(&self, n: usize) -> Result<()> {
        if self.limit == 0 || n == 0 {
            return Ok(());
        }
        let mut next = self
            .next
            .lock()
            .map_err(|_| anyhow!("read budget unavailable"))?;
        let now = std::time::Instant::now();
        let at = (*next).max(now);
        *next = at + std::time::Duration::from_secs_f64(n as f64 / (1048576.0 * self.limit as f64));
        drop(next);
        if at > now {
            std::thread::sleep(at - now);
        }
        Ok(())
    }
}
fn input(
    s: &Source,
    opts: &Options,
    budget: &ReadBudget,
    checkpoint: impl Fn() -> Result<()>,
) -> Result<InFile> {
    let name = checked_path(&s.name)?;
    ensure!(
        if opts.module.is_some() && opts.category == "native" {
            native_path(&name)
        } else {
            asset_allowed(&name)
        },
        "Недопустимый ресурс: {name}"
    );
    ensure!(!link(&s.disk.symlink_metadata()?), "linked input");
    let mut f = File::open(&s.disk)?;
    let meta = f.metadata()?;
    let size = meta.len();
    ensure!(meta.is_file() && size <= MAX_FILE, "invalid input size");
    let mut h = Sha256::new();
    let settings = name.ends_with(".json");
    let shader = name.ends_with(".vcs");
    ensure!(!shader || shader_size(size), "bad shader length: {name}");
    ensure!(
        !settings || size <= crate::public_config::MAX_BYTES,
        "Client settings exceed 1 MiB: {name}"
    );
    let mut buf = vec![0; size.min(BLOCK_SIZE as u64) as usize];
    let mut blocks = vec![];
    let mut left = size;
    loop {
        let n = left.min(BLOCK_SIZE as u64) as usize;
        budget.wait(n)?;
        f.read_exact(&mut buf[..n])?;
        if shader {
            validate_shader(&name, &buf[..n])?;
        }
        ensure!(
            !settings || crate::public_config::validate(&buf[..n]),
            "Проверьте JSON и удалите закрытые настройки из {name}."
        );
        h.update(&buf[..n]);
        blocks.push(digest(&buf[..n]));
        left -= n as u64;
        if left == 0 {
            break;
        }
        checkpoint()?;
    }
    ensure!(
        f.metadata()?.len() == size && f.metadata()?.modified()? == meta.modified()?,
        "source changed: {name}"
    );
    let entry = Entry {
        path: name,
        size,
        sha256: hex::encode(h.finalize()),
        slots: vec![],
    };
    Ok(InFile {
        inspected: InFile::identity(&entry),
        meta: entry,
        disk: s.disk.clone(),
        modified: meta.modified()?,
        blocks,
    })
}
fn pool(threads: usize) -> Result<rayon::ThreadPool> {
    Ok(rayon::ThreadPoolBuilder::new()
        .num_threads(threads.clamp(1, 8))
        .build()?)
}

pub type Progress<'a> = dyn Fn(&str, u64, u64) -> Result<()> + Sync + 'a;
pub fn inspect(sources: &[Source], opts: &Options, progress: &Progress) -> Result<Vec<InFile>> {
    ensure!(
        (1..=150000).contains(&sources.len()),
        "empty package or too many resources"
    );
    let budget = ReadBudget {
        limit: opts.io_mib_s,
        next: std::sync::Mutex::new(std::time::Instant::now()),
    };
    let counter = std::sync::atomic::AtomicU64::new(0);
    let mut files = pool(opts.threads)?.install(|| {
        sources
            .par_iter()
            .map(|s| {
                let file = input(s, opts, &budget, || {
                    let done = counter.load(std::sync::atomic::Ordering::Relaxed);
                    progress("scan", done, sources.len() as u64)
                })
                .with_context(|| s.name.clone())?;
                let n = counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                progress("scan", n, sources.len() as u64)?;
                Ok(file)
            })
            .collect::<Result<Vec<_>>>()
    })?;
    files.sort_by(|a, b| a.meta.path.cmp(&b.meta.path));
    for pair in files.windows(2) {
        ensure!(
            pair[0].meta.path != pair[1].meta.path,
            "case-insensitive duplicate {}",
            pair[0].meta.path
        )
    }
    ensure!(
        files.iter().map(|f| f.blocks.len()).sum::<usize>() <= 300000,
        "too many blocks"
    );
    Ok(files)
}

#[derive(Clone, Copy)]
struct Segment {
    file: usize,
    chunk: usize,
    size: usize,
}
#[derive(Default)]
struct Bin {
    items: Vec<Segment>,
    bytes: u64,
}
impl Bin {
    fn insert(&mut self, segment: Segment, limit: u64, module: bool) -> bool {
        // Modules reserve index space separately. Preserve the historical
        // multipart planner's estimated overhead and existing slot assignments.
        let cost = segment.size as u64 + if module { 0 } else { 896 };
        let max_blocks = if module { MAX_BLOCKS } else { 8192 };
        if self.items.len() >= max_blocks || self.bytes + cost > limit {
            return false;
        }
        self.bytes += cost;
        self.items.push(segment);
        true
    }
}
// Keep old assignments before placing additions. Deletion never shifts later parts.
fn plan(
    files: &mut [InFile],
    previous: Option<&Package>,
    options: &Options,
) -> Result<BTreeMap<u32, Bin>> {
    let limit = u64::from(options.part_mib) << 20;
    let module = options.module.is_some();
    let old = previous
        .into_iter()
        .flat_map(|p| &p.files)
        .map(|f| (&f.path, &f.slots))
        .collect::<HashMap<_, _>>();
    let mut bins = BTreeMap::<u32, Bin>::new();
    let mut extra = vec![];
    for (i, f) in files.iter_mut().enumerate() {
        let prior = old.get(&f.meta.path);
        f.meta.slots = vec![0; f.blocks.len()];
        for j in 0..f.blocks.len() {
            let s = Segment {
                file: i,
                chunk: j,
                size: (f.meta.size - j as u64 * BLOCK_SIZE as u64).min(BLOCK_SIZE as u64) as usize,
            };
            if let Some(&slot) = prior.and_then(|v| v.get(j))
                && bins.entry(slot).or_default().insert(s, limit, module)
            {
                f.meta.slots[j] = slot;
                continue;
            }
            extra.push(s);
        }
    }
    bins.retain(|_, b| !b.items.is_empty());
    let mut next = 0;
    for s in extra {
        let mut chosen = None;
        for (slot, bin) in &mut bins {
            if bin.insert(s, limit, module) {
                chosen = Some(*slot);
                break;
            }
        }
        let slot = if let Some(id) = chosen {
            id
        } else {
            while bins.contains_key(&next) {
                next += 1;
            }
            ensure!(
                next < 4096 && bins.entry(next).or_default().insert(s, limit, module),
                "part limit too small or too many parts"
            );
            next
        };
        files[s.file].meta.slots[s.chunk] = slot;
    }
    for bin in bins.values_mut() {
        bin.items.sort_by_key(|s| (s.file, s.chunk))
    }
    Ok(bins)
}

pub struct Builder<'a> {
    pub options: &'a Options,
    pub signer: &'a dyn IndexSigner,
    pub secret: Option<&'a Secret>,
    pub directory: &'a Path,
    pub progress: &'a Progress<'a>,
}
impl Builder<'_> {
    pub fn build(&self, sources: &[Source], previous: Option<&Package>) -> Result<Package> {
        let files = inspect(sources, self.options, self.progress)?;
        self.pack(files, previous)
    }
    /// Pack an inspected snapshot of an edited module. Reuse authenticated blocks
    /// only when both the encryption context and the compression setting match.
    pub fn rebuild(&self, files: Vec<InFile>, original: &Reader) -> Result<Package> {
        self.pack_inner(files, None, Some(original))
    }
    pub fn pack(&self, files: Vec<InFile>, previous: Option<&Package>) -> Result<Package> {
        self.pack_inner(files, previous, None)
    }
    fn pack_inner(
        &self,
        mut files: Vec<InFile>,
        previous: Option<&Package>,
        original: Option<&Reader>,
    ) -> Result<Package> {
        let o = self.options;
        let max_mib = if o.module.is_some() {
            MAX_MODULE_MIB
        } else {
            960
        };
        ensure!(
            valid_id(&o.id)
                && valid_id(&o.category)
                && o.version > 0
                && (5..=max_mib).contains(&o.part_mib),
            "invalid build options"
        );
        ensure!(
            (1..=150000).contains(&files.len())
                && files.iter().map(|f| f.blocks.len()).sum::<usize>() <= 300000
                && files.iter().all(|f| {
                    f.meta.slots.is_empty()
                        && f.inspected == InFile::identity(&f.meta)
                        && f.meta.size.div_ceil(BLOCK_SIZE as u64).max(1) == f.blocks.len() as u64
                })
                && files.is_sorted_by(|a, b| a.meta.path < b.meta.path),
            "invalid input metadata"
        );
        if let Some(prev) = previous {
            prev.validate()?;
            ensure!(
                prev.id == o.id && prev.version < o.version,
                "package version conflict"
            )
        }
        fs::create_dir_all(self.directory)?;
        ensure!(!link(&self.directory.symlink_metadata()?), "unsafe output");
        let plans = plan(&mut files, previous, o)?;
        let sign_id = key_id(self.signer.public_key().as_bytes());
        let enc_id = self.secret.map(|k| key_id(k.as_slice()));
        ensure!(
            (0..=12).contains(&o.compression),
            "Укажите уровень сжатия от 0 до 12."
        );
        ensure!(
            o.module.is_none() || plans.len() == 1,
            "Модуль превышает размер одной части. Разделите ресурсы."
        );
        let mut reusable = HashMap::new();
        if let Some(reader) = original {
            let old = reader.index();
            if !o.full
                && o.module.is_some()
                && old.package == o.id
                && old.category == o.category
                && old.catalog.as_ref().and_then(|c| c.compression) == Some(o.compression as u8)
                && reader.same_secret(self.secret)
            {
                for (i, b) in old.blocks.iter().enumerate() {
                    reusable.insert((b.path.as_str(), b.position), (reader, i, b));
                }
            }
        }
        let mut result = Package {
            module: o.module.clone(),
            id: o.id.clone(),
            title: o.title.clone(),
            category: o.category.clone(),
            version: o.version,
            priority: o.priority,
            dependencies: o.dependencies.clone(),
            signing_key: sign_id,
            encryption_key: enc_id,
            parts: vec![],
            files: files.iter().map(|f| f.meta.clone()).collect(),
        };
        // Reject invalid metadata before compressing a potentially large module.
        if let Some(module) = &result.module {
            module.validate(&result.id, &result.category, &result.files)?;
            ensure!(
                result.title == module.name && result.dependencies == module.dependencies,
                "inconsistent module"
            );
        }
        let total = files.iter().map(|f| f.meta.size).sum();
        let done = std::sync::atomic::AtomicU64::new(0);
        let advance = |n: u64| {
            let p = done.fetch_add(n, std::sync::atomic::Ordering::Relaxed) + n;
            (self.progress)("pack", p, total)
        };
        let budget = ReadBudget {
            limit: o.io_mib_s,
            next: std::sync::Mutex::new(std::time::Instant::now()),
        };
        let build_part = |(&slot, bin): (&u32, &Bin)| -> Result<Part> {
            let mut fp = Sha256::new();
            fp.update(serde_json::to_vec(&(
                &o.id,
                &o.category,
                slot,
                &result.signing_key,
                &result.encryption_key,
                VERSION,
            ))?);
            for s in &bin.items {
                let f = &files[s.file];
                fp.update(serde_json::to_vec(&(
                    &f.meta.path,
                    f.meta.size,
                    s.chunk,
                    &f.blocks[s.chunk],
                ))?);
            }
            let fingerprint = hex::encode(fp.finalize());
            if o.module.is_none()
                && !o.full
                && let Some(part) = previous.and_then(|p| {
                    p.parts
                        .iter()
                        .find(|p| p.slot == slot && p.fingerprint == fingerprint)
                })
            {
                let path = self.directory.join(format!("{}.gwp", part.asset.sha256));
                let existing = if path.exists() {
                    !link(&path.symlink_metadata()?) && file_hash(&path)? == part.asset.sha256
                } else {
                    !part.asset.urls.is_empty()
                };
                if existing {
                    advance(bin.items.iter().map(|s| s.size as u64).sum())?;
                    return Ok(part.clone());
                }
            }
            let mut data = Sha256::new();
            let mut idx = Index {
                catalog: o.module.clone().map(|module| Catalog {
                    module,
                    compression: Some(o.compression as u8),
                    files: result.files.clone(),
                    data_sha256: String::new(),
                }),
                package: o.id.clone(),
                category: o.category.clone(),
                slot,
                generation: o.version,
                signing_key: result.signing_key.clone(),
                encryption_key: result.encryption_key.clone(),
                blocks: vec![],
            };
            let mut tmp = NamedTempFile::new_in(self.directory)?;
            let h = header(self.secret.is_some());
            let mut offset = HEADER_SIZE;
            {
                let mut out = BufWriter::with_capacity(256 * 1024, tmp.as_file_mut());
                out.write_all(&h)?;
                for s in &bin.items {
                    let f = &files[s.file];
                    let pos = (s.chunk * BLOCK_SIZE) as u64;
                    if let Some(&(reader, i, prior)) = reusable.get(&(f.meta.path.as_str(), pos))
                        && prior.total == f.meta.size
                        && prior.size as usize == s.size
                        && prior.hash == f.blocks[s.chunk]
                    {
                        // Offset and package generation are outside Block::aad.
                        // Copy the entire old encoding; changed blocks get fresh nonces below.
                        budget.wait(prior.stored as usize)?;
                        let raw = reader.verified_stored(i)?;
                        let mut b = prior.clone();
                        b.offset = offset;
                        offset += raw.len() as u64;
                        data.update(raw.as_slice());
                        out.write_all(&raw)?;
                        idx.blocks.push(b);
                        advance(s.size as u64)?;
                        continue;
                    }
                    let mut input = File::open(&f.disk)?;
                    input.seek(SeekFrom::Start(pos))?;
                    budget.wait(s.size)?;
                    let mut bytes = Zeroizing::new(vec![0; s.size]);
                    input.read_exact(&mut bytes)?;
                    ensure!(
                        digest(&bytes) == f.blocks[s.chunk],
                        "source changed: {}",
                        f.meta.path
                    );
                    let mut b = Block {
                        path: f.meta.path.clone(),
                        total: f.meta.size,
                        position: pos,
                        size: s.size as u32,
                        stored: 0,
                        offset,
                        zstd: false,
                        nonce: None,
                        hash: f.blocks[s.chunk].clone(),
                    };
                    if o.compression > 0
                        && bytes.len() >= 128
                        && !matches!(
                            b.path.rsplit('.').next(),
                            Some("jpg" | "png" | "jpeg" | "ogg" | "mp3" | "webp" | "woff2")
                        )
                    {
                        let sample = &bytes[..bytes.len().min(64 * 1024)];
                        if sample.len() == bytes.len()
                            || zstd::bulk::compress(sample, 1)?.len() * 100 < sample.len() * 98
                        {
                            let compressed =
                                Zeroizing::new(zstd::bulk::compress(&bytes, o.compression)?);
                            if compressed.len() + 32 < bytes.len() {
                                bytes = compressed;
                                b.zstd = true;
                            }
                        }
                    }
                    if let Some(key) = self.secret {
                        let mut nonce = [0; 24];
                        OsRng.fill_bytes(&mut nonce);
                        b.nonce = Some(hex::encode(nonce));
                        let cipher = XChaCha20Poly1305::new(key.as_slice().into());
                        bytes = Zeroizing::new(
                            cipher
                                .encrypt(
                                    XNonce::from_slice(&nonce),
                                    Payload {
                                        msg: &bytes,
                                        aad: &b.aad(&o.id),
                                    },
                                )
                                .map_err(|_| anyhow!("encryption failed"))?,
                        );
                    }
                    b.stored = bytes.len() as u32;
                    offset += bytes.len() as u64;
                    if idx.catalog.is_some() {
                        data.update(bytes.as_slice());
                    }
                    out.write_all(&bytes)?;
                    idx.blocks.push(b);
                    advance(s.size as u64)?;
                }
                if let Some(c) = &mut idx.catalog {
                    c.data_sha256 = hex::encode(data.finalize());
                }
                idx.validate(offset)?;
                let raw = serde_json::to_vec(&idx)?;
                ensure!(raw.len() <= MAX_INDEX, "index too large");
                let signature = self.signer.sign_index(&h, &raw)?;
                authenticate(&self.signer.public_key(), &h, &raw, &signature)?;
                out.write_all(&raw)?;
                out.write_all(&(raw.len() as u32).to_le_bytes())?;
                out.write_all(&signature)?;
                out.flush()?;
            }
            tmp.as_file().sync_all()?;
            let size = tmp.as_file().metadata()?.len();
            ensure!(size <= MAX_PART, "part exceeds hard limit");
            let sha256 = file_hash_with(tmp.path(), |n| (self.progress)("hash", n, size))?;
            let dst = safe_join(self.directory, &format!("{sha256}.gwp"), true)?;
            tmp.persist(&dst)?;
            Ok(Part {
                slot,
                generation: o.version,
                fingerprint,
                asset: Asset {
                    sha256,
                    size,
                    urls: vec![],
                },
            })
        };
        result.parts = pool(o.threads)?
            .install(|| plans.par_iter().map(build_part).collect::<Result<Vec<_>>>())?;
        result.parts.sort_by_key(|p| p.slot);
        for f in files {
            let m = f.disk.symlink_metadata()?;
            if link(&m) || m.len() != f.meta.size || m.modified()? != f.modified {
                bail!("snapshot changed: {}", f.meta.path)
            }
        }
        result.validate()?;
        Ok(result)
    }
}

#[test]
fn module_budget_counts_bytes_and_blocks_separately() {
    let mut bin = Bin::default();
    let insert = |bin: &mut Bin, size| {
        let chunk = bin.items.len();
        bin.insert(
            Segment {
                file: 0,
                chunk,
                size,
            },
            MAX_MODULE_BYTES,
            true,
        )
    };
    // One large map and 8191 empty files exceed the old 8192-segment cap.
    for _ in 0..MAX_MODULE_BYTES / BLOCK_SIZE as u64 {
        assert!(insert(&mut bin, BLOCK_SIZE));
    }
    for _ in 1..8192 {
        assert!(insert(&mut bin, 0));
    }
    assert_eq!(bin.bytes, MAX_MODULE_BYTES);
    assert!(!insert(&mut bin, 1));
}
