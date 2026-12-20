use crate::*;
use anyhow::{Context, Result, anyhow, ensure};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use lru::LruCache;
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::Arc;

pub struct Reader {
    file: Mutex<File>,
    index: Index,
    secret: Option<Secret>,
    size: u64,
}
/// Parse and authenticate metadata before allocating any compression buffers.
pub fn read_index<R: Read + Seek>(f: &mut R, public: &VerifyingKey) -> Result<(Index, u64)> {
    let size = f.seek(SeekFrom::End(0))?;
    ensure!(
        (HEADER_SIZE + TRAILER_SIZE..=MAX_PART).contains(&size),
        "GWP size out of bounds"
    );
    f.rewind()?;
    let mut h = [0; 12];
    f.read_exact(&mut h)?;
    ensure!(
        h == header(false) || h == header(true),
        "invalid GWP version, flags or magic"
    );
    f.seek(SeekFrom::End(-(TRAILER_SIZE as i64)))?;
    let mut len = [0; 4];
    f.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    ensure!(
        len > 0 && len <= MAX_INDEX && len as u64 <= size - HEADER_SIZE - TRAILER_SIZE,
        "bad index length"
    );
    let mut sig = [0; 64];
    f.read_exact(&mut sig)?;
    let end = size - TRAILER_SIZE - len as u64;
    f.seek(SeekFrom::Start(end))?;
    let mut raw = vec![0; len];
    f.read_exact(&mut raw)?;
    let idx = authenticate(public, &h, &raw, &sig)?;
    idx.validate(end)?;
    Ok((idx, size))
}

impl Reader {
    pub fn open(path: &Path, key: &VerifyingKey, secret: Option<&Secret>) -> Result<Self> {
        ensure!(!link(&path.symlink_metadata()?), "linked GWP");
        let mut f = File::open(path)?;
        let (index, size) = read_index(&mut f, key)?;
        let secret = if let Some(id) = &index.encryption_key {
            let k = secret.context("decryption key required")?;
            ensure!(*id == key_id(k.as_slice()), "wrong decryption key");
            Some(k.clone())
        } else {
            None
        };
        Ok(Self {
            file: Mutex::new(f),
            index,
            secret,
            size,
        })
    }
    pub fn index(&self) -> &Index {
        &self.index
    }
    pub fn verify(&self) -> Result<()> {
        for i in 0..self.index.blocks.len() {
            self.block(i)?;
        }
        Ok(())
    }
    pub fn block(&self, i: usize) -> Result<Vec<u8>> {
        let b = self.index.blocks.get(i).context("no such block")?;
        let mut data = vec![0; b.stored as usize];
        {
            let mut file = self.file.lock();
            file.seek(SeekFrom::Start(b.offset))?;
            file.read_exact(&mut data)?;
        }
        if let Some(key) = &self.secret {
            let cipher = XChaCha20Poly1305::new(key.as_slice().into());
            let mut nonce = [0; 24];
            hex::decode_to_slice(b.nonce.as_ref().context("missing nonce")?, &mut nonce)?;
            data = cipher
                .decrypt(
                    XNonce::from_slice(&nonce),
                    Payload {
                        msg: &data,
                        aad: &b.aad(&self.index.package),
                    },
                )
                .map_err(|_| anyhow!("authentication tag mismatch"))?;
        }
        if b.zstd {
            let mut decoder = zstd::bulk::Decompressor::new()?;
            decoder.set_parameter(zstd::zstd_safe::DParameter::WindowLogMax(23))?;
            data = decoder.decompress(&data, b.size as usize)?;
        }
        ensure!(
            data.len() == b.size as usize && digest(&data) == b.hash,
            "corrupt block {}",
            b.path
        );
        Ok(data)
    }
}
#[derive(Default)]
pub struct Keys {
    pub signing: Vec<VerifyingKey>,
    pub secrets: HashMap<String, Secret>,
}
impl Keys {
    pub fn add_secret(&mut self, s: Secret) {
        self.secrets.insert(key_id(s.as_slice()), s);
    }
}
#[derive(Clone, Copy)]
struct Location(usize, usize);
struct FileMap {
    len: u64,
    hash: String,
    blocks: Vec<Location>,
}
type Cache = LruCache<(usize, usize), Arc<Zeroizing<Vec<u8>>>>;
pub struct Vfs {
    readers: Vec<Reader>,
    files: BTreeMap<String, FileMap>,
    cache: Mutex<Cache>,
}
impl Vfs {
    pub fn mount(dir: &Path, m: &Manifest, keys: &Keys, cache_mib: usize) -> Result<Self> {
        m.validate()?;
        let n = NonZeroUsize::new((cache_mib.clamp(4, 512) * 1024 * 1024) / BLOCK_SIZE).unwrap();
        let mut v = Self {
            readers: vec![],
            files: BTreeMap::new(),
            cache: Mutex::new(LruCache::new(n)),
        };
        let mut packages = m.packages.iter().collect::<Vec<_>>();
        packages.sort_by_key(|p| p.priority);
        let mut counts = 0usize;
        for pkg in packages {
            let key = keys
                .signing
                .iter()
                .find(|k| key_id(k.as_bytes()) == pkg.signing_key)
                .context("untrusted package key")?;
            let secret = pkg
                .encryption_key
                .as_ref()
                .and_then(|id| keys.secrets.get(id));
            let mut map = HashMap::new();
            for p in &pkg.parts {
                ensure!(v.readers.len() < 1024, "too many open parts");
                let path = safe_join(dir, &format!("{}.gwp", p.asset.sha256), false)?;
                let reader =
                    Reader::open(&path, key, secret).with_context(|| path.display().to_string())?;
                let idx = reader.index();
                ensure!(
                    idx.package == pkg.id
                        && idx.category == pkg.category
                        && idx.slot == p.slot
                        && idx.generation == p.generation
                        && idx.encryption_key == pkg.encryption_key
                        && reader.size == p.asset.size,
                    "part does not match manifest"
                );
                counts += idx.blocks.len();
                ensure!(counts <= 300000, "too many mounted blocks");
                for (i, b) in idx.blocks.iter().enumerate() {
                    ensure!(
                        map.insert((b.path.clone(), b.position), Location(v.readers.len(), i))
                            .is_none(),
                        "overlapping part"
                    );
                }
                v.readers.push(reader);
            }
            for f in &pkg.files {
                let mut blocks = Vec::with_capacity(f.slots.len());
                for (i, slot) in f.slots.iter().enumerate() {
                    let loc = map
                        .remove(&(f.path.clone(), i as u64 * BLOCK_SIZE as u64))
                        .context("missing file segment")?;
                    let idx = v.readers[loc.0].index();
                    ensure!(
                        idx.slot == *slot && idx.blocks[loc.1].total == f.size,
                        "slot mismatch"
                    );
                    blocks.push(loc);
                }
                v.files.insert(
                    f.path.clone(),
                    FileMap {
                        len: f.size,
                        hash: f.sha256.clone(),
                        blocks,
                    },
                );
            }
            ensure!(map.is_empty(), "unsigned file mapping");
        }
        Ok(v)
    }
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.files.keys().map(String::as_str)
    }
    fn lookup(&self, path: &str) -> Result<&FileMap> {
        self.files
            .get(&checked_path(path)?)
            .context("resource not found")
    }
    pub fn len(&self, path: &str) -> Result<u64> {
        Ok(self.lookup(path)?.len)
    }
    fn load(&self, loc: Location) -> Result<Arc<Zeroizing<Vec<u8>>>> {
        let id = (loc.0, loc.1);
        if let Some(v) = self.cache.lock().get(&id) {
            return Ok(v.clone());
        }
        let data = Arc::new(Zeroizing::new(self.readers[loc.0].block(loc.1)?));
        self.cache.lock().put(id, data.clone());
        Ok(data)
    }
    pub fn read(&self, path: &str, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let file = self.lookup(path)?;
        ensure!(offset <= file.len, "offset past EOF");
        let n = (file.len - offset).min(buf.len() as u64) as usize;
        let mut done = 0usize;
        while done < n {
            let pos = offset + done as u64;
            let block = self.load(file.blocks[(pos / BLOCK_SIZE as u64) as usize])?;
            let start = (pos % BLOCK_SIZE as u64) as usize;
            let count = (block.len() - start).min(n - done);
            buf[done..done + count].copy_from_slice(&block[start..start + count]);
            done += count;
        }
        Ok(n)
    }
    pub fn copy_to(&self, path: &str, w: &mut impl Write) -> Result<()> {
        let f = self.lookup(path)?;
        let mut h = Sha256::new();
        for &loc in &f.blocks {
            let data = self.load(loc)?;
            h.update(data.as_slice());
            w.write_all(&data)?;
        }
        ensure!(hex::encode(h.finalize()) == f.hash, "file digest mismatch");
        Ok(())
    }
    /// Conventional Source assets only. Lua stays inside the verified in-process VFS.
    pub fn materialize(&self, path: &str, root: &Path) -> Result<()> {
        ensure!(asset_allowed(path), "cannot export script");
        let file = safe_join(root, path, true)?;
        let mut tmp = tempfile::NamedTempFile::new_in(file.parent().context("no parent")?)?;
        self.copy_to(path, &mut tmp)?;
        tmp.as_file().sync_all()?;
        tmp.persist(file)?;
        Ok(())
    }
}
