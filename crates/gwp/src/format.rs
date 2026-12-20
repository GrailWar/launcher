use crate::{asset_allowed, checked_path, client_script, is_hash, valid_id};
use anyhow::{Result, ensure};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, path::Path};
use zeroize::Zeroizing;

pub const VERSION: u16 = 1;
pub const BLOCK_SIZE: usize = 4 * 1024 * 1024;
pub const MAX_INDEX: usize = 16 * 1024 * 1024;
pub const MAX_PART: u64 = 1024 * 1024 * 1024;
pub const MAX_FILE: u64 = 64 * 1024 * 1024 * 1024;
pub const MAX_BLOCKS: usize = 32768;
pub const MAGIC: [u8; 8] = *b"GWP\x1a\r\n\0\0";
pub const HEADER_SIZE: u64 = 12;
pub const TRAILER_SIZE: u64 = 68;
pub type Secret = Zeroizing<[u8; 32]>;
pub fn digest(b: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(b))
}
pub fn file_hash(p: impl AsRef<Path>) -> Result<String> {
    let mut f = File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = vec![0; 256 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

pub fn key32(s: &str) -> Result<[u8; 32]> {
    ensure!(s.len() == 64, "expected 32-byte hex key");
    let mut out = [0; 32];
    hex::decode_to_slice(s, &mut out)?;
    Ok(out)
}
pub fn public(s: &str) -> Result<VerifyingKey> {
    Ok(VerifyingKey::from_bytes(&key32(s)?)?)
}
pub fn key_id(key: &[u8]) -> String {
    digest(key)[..16].to_owned()
}
pub fn header(encrypted: bool) -> [u8; 12] {
    let mut h = [0; 12];
    h[..8].copy_from_slice(&MAGIC);
    h[8..10].copy_from_slice(&VERSION.to_le_bytes());
    h[10..].copy_from_slice(&u16::from(encrypted).to_le_bytes());
    h
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Block {
    pub path: String,
    pub total: u64,
    pub position: u64,
    pub size: u32,
    pub offset: u64,
    pub stored: u32,
    pub zstd: bool,
    pub hash: String,
    pub nonce: Option<String>,
}
impl Block {
    pub fn aad(&self, package: &str) -> Vec<u8> {
        format!(
            "GWP1\0{package}\0{}\0{}\0{}\0{}\0{}",
            self.path, self.position, self.size, self.total, self.hash
        )
        .into_bytes()
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Index {
    pub package: String,
    pub category: String,
    pub slot: u32,
    pub generation: u64,
    pub signing_key: String,
    pub encryption_key: Option<String>,
    pub blocks: Vec<Block>,
}
impl Index {
    pub fn validate(&self, data_end: u64) -> Result<()> {
        ensure!(
            valid_id(&self.package) && valid_id(&self.category) && self.generation > 0,
            "invalid package identity"
        );
        ensure!(
            (1..=MAX_BLOCKS).contains(&self.blocks.len()),
            "invalid block count"
        );
        ensure!(
            self.encryption_key
                .as_ref()
                .is_none_or(|k| k.len() == 16 && k.bytes().all(|c| c.is_ascii_hexdigit())),
            "invalid key ID"
        );
        let mut next = HEADER_SIZE;
        let mut seen = std::collections::BTreeSet::new();
        for b in &self.blocks {
            ensure!(
                b.path == checked_path(&b.path)? && is_hash(&b.hash),
                "invalid block name/hash"
            );
            if b.path.ends_with(".lua") {
                client_script(&b.path)?
            } else {
                ensure!(asset_allowed(&b.path), "unsupported asset {}", b.path)
            }
            ensure!(
                b.total <= MAX_FILE
                    && b.position <= b.total
                    && b.position % (BLOCK_SIZE as u64) == 0
                    && (b.position < b.total || b.total == 0),
                "invalid segment"
            );
            ensure!(
                b.size as u64 == (b.total - b.position).min(BLOCK_SIZE as u64),
                "invalid raw size"
            );
            ensure!(seen.insert((&b.path, b.position)), "duplicate segment");
            let tag = if self.encryption_key.is_some() { 16 } else { 0 };
            ensure!(
                b.nonce.is_some() == (tag != 0)
                    && b.nonce
                        .as_ref()
                        .is_none_or(|v| v.len() == 48 && v.bytes().all(|c| c.is_ascii_hexdigit())),
                "bad nonce"
            );
            ensure!(
                b.offset == next
                    && b.stored >= tag
                    && b.stored - tag <= b.size
                    && (if b.zstd {
                        b.stored > tag && b.stored - tag < b.size
                    } else {
                        b.stored - tag == b.size
                    }),
                "invalid physical extent"
            );
            next = next
                .checked_add(b.stored as u64)
                .ok_or_else(|| anyhow::anyhow!("offset overflow"))?;
            ensure!(next <= data_end, "extent outside payload");
        }
        ensure!(next == data_end, "unindexed bytes");
        Ok(())
    }
}
pub trait IndexSigner: Sync {
    fn public_key(&self) -> VerifyingKey;
    fn sign_index(&self, header: &[u8; 12], raw: &[u8]) -> Result<[u8; 64]>;
}
impl IndexSigner for SigningKey {
    fn public_key(&self) -> VerifyingKey {
        self.verifying_key()
    }
    fn sign_index(&self, h: &[u8; 12], raw: &[u8]) -> Result<[u8; 64]> {
        Ok(self.sign(&[h.as_slice(), raw].concat()).to_bytes())
    }
}
pub fn authenticate(
    key: &VerifyingKey,
    h: &[u8; 12],
    raw: &[u8],
    signature: &[u8; 64],
) -> Result<Index> {
    ensure!(
        raw.len() <= MAX_INDEX && (*h == header(false) || *h == header(true)),
        "unsupported GWP header"
    );
    key.verify_strict(
        &[h.as_slice(), raw].concat(),
        &Signature::from_bytes(signature),
    )?;
    let idx: Index = serde_json::from_slice(raw)?;
    ensure!(
        idx.signing_key == key_id(key.as_bytes()) && *h == header(idx.encryption_key.is_some()),
        "wrong key or flags"
    );
    Ok(idx)
}
