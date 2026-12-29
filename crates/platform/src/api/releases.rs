use super::{Api, Server, checked};
use crate::catalog::{Assignment, LEGACY_PROJECT, MAX_ASSIGNMENT, VerifiedBuild, channel_valid};
use anyhow::{Context, Result, ensure};
use gwp::{Envelope, Manifest, digest};
use parking_lot::Mutex;
use reqwest::{Method, RequestBuilder, Response, StatusCode, header};
use std::{io::Read, path::Path, sync::Arc};
use url::Url;
use zstd::stream::raw::{DParameter, Decoder, Operation};

// Only the latest assignment (at most 2 MiB) is retained in memory. An
// authenticated GET is still required on every visit, including after repair.
#[derive(Clone, Default)]
pub(super) struct AssignmentCache(Arc<Mutex<Option<Arc<CachedAssignment>>>>);

struct CachedAssignment {
    account: String,
    url: Url,
    channel: String,
    generation: u64,
    tag: String,
    envelope: Envelope,
}

pub(super) fn document_tag(bytes: &[u8]) -> String {
    format!("\"{}\"", digest(bytes))
}

pub(super) fn etag(response: &Response) -> Option<&str> {
    let mut values = response.headers().get_all(header::ETAG).iter();
    let tag = values.next()?.to_str().ok()?;
    let hash = tag.strip_prefix('"')?.strip_suffix('"')?;
    (values.next().is_none() && gwp::is_hash(hash)).then_some(tag)
}

// Caddy can encode full manifests and catalogs. Conditional requests keep
// their original strong validators; never negotiate this on secrets or GWP.
fn full_document(request: RequestBuilder) -> RequestBuilder {
    request.header(header::ACCEPT_ENCODING, "zstd")
}

pub(super) async fn metadata(mut response: Response, max: usize) -> Result<Vec<u8>> {
    if !response.status().is_success() {
        return checked(response, max).await;
    }
    let mut encodings = response.headers().get_all(header::CONTENT_ENCODING).iter();
    let encoding = encodings
        .next()
        .map(|v| v.as_bytes())
        .unwrap_or(b"identity");
    ensure!(encodings.next().is_none(), "Неоднозначное сжатие ответа.");
    if encoding.eq_ignore_ascii_case(b"identity") {
        return checked(response, max).await;
    }
    ensure!(
        encoding.eq_ignore_ascii_case(b"zstd"),
        "Неизвестное сжатие ответа."
    );
    // Bound the window (8 MiB), network input and decoded output separately.
    // Do not allocate based on an untrusted frame size or retain a second copy.
    let mut decoder = Decoder::new()?;
    decoder.set_parameter(DParameter::WindowLogMax(23))?;
    let mut block = vec![0; 128 << 10];
    let mut body = Vec::new();
    let mut remaining = max;
    let mut complete = false;
    while let Some(chunk) = response.chunk().await? {
        ensure!(chunk.len() <= remaining, "Ответ сервера слишком большой.");
        remaining -= chunk.len();
        let mut input = chunk.as_ref();
        while !input.is_empty() {
            let step = decoder.run_on_buffers(input, &mut block)?;
            ensure!(
                step.bytes_read != 0 || step.bytes_written != 0,
                "Ошибка распаковки."
            );
            ensure!(
                step.bytes_written <= max - body.len(),
                "Ответ сервера слишком большой."
            );
            body.extend_from_slice(&block[..step.bytes_written]);
            input = &input[step.bytes_read..];
            complete = step.remaining == 0;
            if step.bytes_written == block.len() {
                tokio::task::yield_now().await;
            }
        }
    }
    ensure!(complete, "Неполный сжатый ответ сервера.");
    Ok(body)
}

impl Api {
    async fn assignment(
        &self,
        project: &str,
        server: &Server,
        request: RequestBuilder,
    ) -> Result<Assignment> {
        let mut request = request.build()?;
        let url = request.url().clone();
        let account = self.account_key();
        let previous = self.assignment.0.lock().clone().filter(|v| {
            v.account == account
                && v.url == url
                && v.channel == server.channel
                && v.generation == server.generation
        });
        if let Some(v) = &previous {
            request
                .headers_mut()
                .insert(header::IF_NONE_MATCH, v.tag.parse()?);
        }
        let response = self.http.execute(request).await?;
        let verify = |env: &Envelope| {
            Assignment::verify(
                env,
                &self.trust,
                project,
                &server.channel,
                server.generation,
            )
        };
        if response.status() == StatusCode::NOT_MODIFIED {
            let cached = previous
                .filter(|v| etag(&response) == Some(v.tag.as_str()))
                .context("Не удалось подтвердить актуальность назначения.")?;
            return verify(&cached.envelope);
        }
        let tag = etag(&response).map(str::to_owned);
        let bytes = checked(response, 2 * MAX_ASSIGNMENT).await?;
        let envelope = serde_json::from_slice(&bytes)?;
        let assignment = verify(&envelope)?;
        if let Some(tag) = tag.filter(|tag| *tag == document_tag(&bytes)) {
            *self.assignment.0.lock() = Some(Arc::new(CachedAssignment {
                account,
                url,
                channel: server.channel.clone(),
                generation: server.generation,
                tag,
                envelope,
            }));
        }
        Ok(assignment)
    }

    pub async fn project_release(&self, project: &str, server: &Server) -> Result<VerifiedBuild> {
        ensure!(
            self.steam_login()
                && crate::projects::valid_project(project)
                && server.valid_id()
                && channel_valid(&server.channel)
                && server.generation > 0,
            "Нет доступного выпуска."
        );
        let get = |item: &str| {
            self.v2(Method::GET, &format!("projects/{project}/{item}"))
                .query(&[("server", &server.id)])
        };
        let assignment = self.assignment(project, server, get("assignment")).await?;
        let release = format!("releases/{}.json", assignment.runtime_envelope_sha256);
        let cached = read_metadata(&self.root, &release, 2 * gwp::MAX_MANIFEST)
            .filter(|bytes| digest(bytes) == assignment.runtime_envelope_sha256);
        let downloaded = cached.is_none();
        let raw = match cached {
            Some(raw) => raw,
            None => {
                metadata(
                    full_document(get("manifest")).send().await?,
                    2 * gwp::MAX_MANIFEST,
                )
                .await?
            }
        };
        let build = assignment.bind(&self.trust, raw)?;
        for (i, r) in build.assignment.catalog_refs.iter().enumerate() {
            let catalog = &r.catalog_id;
            let rel = format!("projects/{project}/catalogs/{catalog}.json");
            if let Some(raw) = read_metadata(&self.root, &rel, 2 * gwp::MAX_CATALOG)
                && let Ok(env) = serde_json::from_slice(&raw)
                && build.check_catalog(&self.trust, i, &env).is_ok()
            {
                continue;
            }
            let bytes = metadata(
                full_document(get(&format!("catalogs/{catalog}")))
                    .send()
                    .await?,
                2 * gwp::MAX_CATALOG,
            )
            .await?;
            let descriptor: Envelope = serde_json::from_slice(&bytes)?;
            build.check_catalog(&self.trust, i, &descriptor)?;
            gw_session::atomic(&gwp::safe_join(&self.root, &rel, true)?, &bytes)?;
        }
        if downloaded {
            // Opening the module list may precede the first installation.
            // Only persist the exact Runtime after every catalog has passed.
            gw_session::atomic(&gwp::safe_join(&self.root, &release, true)?, &build.raw)?;
        }
        Ok(build)
    }

    pub async fn manifest(&self, channel: &str) -> Result<Option<(Envelope, Manifest)>> {
        ensure!(self.steam_login(), "Для Garry’s Mod войдите через Steam.");
        ensure!(channel_valid(channel), "Неизвестный канал.");
        let installed = crate::projects::state(&self.root, LEGACY_PROJECT)
            .ok()
            .filter(|v| v.channel == channel && gwp::is_hash(&v.manifest));
        let get = || self.get("manifest").query(&[("channel", channel)]);
        let request = match &installed {
            Some(v) => get().header(header::IF_NONE_MATCH, format!("\"{}\"", v.manifest)),
            None => full_document(get()),
        };
        let mut r = request.send().await?;
        if r.status() == StatusCode::NOT_MODIFIED {
            let state = installed
                .filter(|v| etag(&r) == Some(format!("\"{}\"", v.manifest).as_str()))
                .context("Не удалось подтвердить актуальность манифеста.")?;
            if let Ok(release) = crate::install::verified_release(&self.root, &state, &self.trust) {
                return Ok(Some(release));
            }
            // Corrupt local data must not prevent a full repair. The
            // unconditional retry still needs a trusted, signed response.
            r = full_document(get()).send().await?;
        }
        if r.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let env: Envelope = serde_json::from_slice(&metadata(r, gwp::MAX_MANIFEST * 2).await?)?;
        let keys = self.trust.keys()?;
        ensure!(
            !keys.is_empty(),
            "В сборке отсутствует доверенный ключ выпусков GrailWar."
        );
        let m = env
            .verify(&keys, channel, 1)
            .context("Проверка подписи манифеста не пройдена.")?;
        Ok(Some((env, m)))
    }
}

fn read_metadata(root: &Path, rel: &str, max: usize) -> Option<Vec<u8>> {
    let path = gwp::safe_join(root, rel, false).ok()?;
    let file = std::fs::File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    if size > max as u64 {
        return None;
    }
    let mut buffer = Vec::with_capacity(size as usize);
    file.take(max as u64 + 1).read_to_end(&mut buffer).ok()?;
    (buffer.len() <= max).then_some(buffer)
}
