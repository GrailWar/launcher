//! Project-bound GWP metadata. The catalog describes a complete object; it
//! never substitutes for verification of the bytes on the player's machine.
use crate::*;
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};

pub const CATALOG_DOMAIN: &[u8] = b"grailwar/catalog/v2\0";
pub const MAX_CATALOG: usize = 23 << 20;

pub struct VerifiedObject {
    pub index: Index,
    pub size: u64,
    pub sha256: String,
    pub header: [u8; 12],
    pub raw_index: Vec<u8>,
    pub signature: [u8; 64],
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogV2 {
    pub schema: u32,
    pub project_id: String,
    pub adapter_id: String,
    pub package_id: String,
    pub package_version: u64,
    pub format: String,
    pub size: u64,
    pub sha256: String,
    pub index_sha256: String,
    pub key_id: String,
    pub header: String,
    pub index: String,
    pub index_signature: String,
}

impl Envelope {
    /// The ID is the digest of the *original* signed payload, without the
    /// domain separator, outer JSON, base64 encoding or signature.
    pub fn payload_hash(&self) -> Result<String> {
        ensure!(
            self.payload.len() <= MAX_MANIFEST.div_ceil(3) * 4,
            "oversized envelope"
        );
        Ok(digest(STANDARD.decode(&self.payload)?))
    }

    pub fn verify_catalog(
        &self,
        keys: &[VerifyingKey],
        project: &str,
        id: &str,
    ) -> Result<(CatalogV2, Index)> {
        let body = self.verified_payload(keys, CATALOG_DOMAIN, MAX_CATALOG)?;
        ensure!(
            valid_id(project) && digest(&body) == id,
            "unexpected catalog"
        );
        let c: CatalogV2 = serde_json::from_slice(&body)?;
        ensure!(
            c.schema == 2
                && c.project_id == project
                && c.adapter_id == "gmod"
                && c.key_id == self.key_id
                && c.format == "gwp1"
                && is_hash(&c.sha256)
                && (81..=MAX_PART).contains(&c.size)
                && c.index.len() <= MAX_INDEX.div_ceil(3) * 4
                && c.header.len() == 16
                && c.index_signature.len() == 88,
            "invalid GWP catalog"
        );
        let raw = STANDARD.decode(&c.index)?;
        let header = STANDARD.decode(&c.header)?;
        let signature = STANDARD.decode(&c.index_signature)?;
        ensure!(
            digest(&raw) == c.index_sha256
                && c.size >= HEADER_SIZE + TRAILER_SIZE + raw.len() as u64,
            "wrong index digest or size"
        );
        #[derive(Deserialize)]
        struct SignerID {
            signing_key: String,
        }
        let who: SignerID = serde_json::from_slice(&raw)?;
        let signer = keys
            .iter()
            .find(|k| key_id(k.as_bytes()) == who.signing_key)
            .context("untrusted package key")?;
        let idx = authenticate(
            signer,
            header.as_slice().try_into()?,
            &raw,
            signature.as_slice().try_into()?,
        )?;
        idx.validate(c.size - TRAILER_SIZE - raw.len() as u64)?;
        ensure!(
            idx.catalog.is_some()
                && idx.package == c.package_id
                && idx.generation == c.package_version,
            "catalog does not describe the signed index"
        );
        Ok((c, idx))
    }
}
