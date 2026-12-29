use super::*;
use crate::activation::Active;
use gwp::{Envelope, digest};
use std::fs;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    time::timeout,
};

struct Site(TcpListener);
impl Api {
    pub(crate) fn loopback(root: &Path, port: u16, token: String) -> Result<Self> {
        ensure!(port != 0 && gwp::is_hash(&token), "Invalid test session");
        let mut api = Self::new(root, "launcher")?;
        api.http = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()?;
        api.trust.origin = format!("http://127.0.0.1:{port}");
        api.token = Zeroizing::new(token);
        Ok(api)
    }
}
impl Site {
    async fn local(root: &Path) -> Result<(Self, Api)> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let api = Api::loopback(root, listener.local_addr()?.port(), random_id())?;
        Ok((Self(listener), api))
    }

    async fn reply(
        &self,
        path: &str,
        condition: Option<&str>,
        status: u16,
        tag: Option<&str>,
        body: &[u8],
    ) -> Result<()> {
        let etag = tag.map(|t| format!("ETag: {t}\r\n")).unwrap_or_default();
        self.serve(path, condition, status, &etag, body).await
    }

    async fn compressed(&self, path: &str, body: &[u8]) -> Result<()> {
        let compressed = zstd::stream::encode_all(body, 1)?;
        let fields = format!(
            "Content-Encoding: zstd\r\nETag: \"{}-zstd\"\r\n",
            digest(body)
        );
        self.serve(path, None, 200, &fields, &compressed).await
    }

    async fn serve(
        &self,
        path: &str,
        condition: Option<&str>,
        status: u16,
        fields: &str,
        body: &[u8],
    ) -> Result<()> {
        let (mut socket, _) = timeout(Duration::from_secs(5), self.0.accept()).await??;
        let mut lines = BufReader::new(&mut socket).lines();
        assert_eq!(
            lines.next_line().await?.unwrap(),
            format!("GET {path} HTTP/1.1")
        );
        let mut validator = None;
        let mut encoding = None;
        let mut authenticated = false;
        while let Some(line) = lines.next_line().await? {
            if line.is_empty() {
                break;
            }
            let (name, value) = line.split_once(": ").unwrap();
            if name.eq_ignore_ascii_case("if-none-match") {
                assert!(validator.replace(value.to_owned()).is_none());
            }
            if name.eq_ignore_ascii_case("accept-encoding") {
                assert!(encoding.replace(value.to_owned()).is_none());
            }
            if name.eq_ignore_ascii_case("authorization") {
                authenticated = value.strip_prefix("Bearer ").is_some_and(gwp::is_hash);
            }
        }
        assert!(authenticated);
        assert_eq!(validator.as_deref(), condition);
        let full =
            condition.is_none() && (path.contains("/manifest?") || path.contains("/catalogs/"));
        assert_eq!(encoding.as_deref(), full.then_some("zstd"), "{path}");
        let headers = format!("HTTP/1.1 {status} Test\r\n{fields}Connection: close\r\n");
        socket.write_all(headers.as_bytes()).await?;
        if fields.contains("Content-Encoding:") {
            socket
                .write_all(b"Transfer-Encoding: chunked\r\n\r\n")
                .await?;
            // Split the frame header and the end marker across HTTP chunks.
            for chunk in body.chunks(3) {
                socket
                    .write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
                    .await?;
                socket.write_all(chunk).await?;
                socket.write_all(b"\r\n").await?;
            }
            socket.write_all(b"0\r\n\r\n").await?;
        } else {
            socket
                .write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes())
                .await?;
            socket.write_all(body).await?;
        }
        Ok(())
    }
}

#[tokio::test]
async fn metadata_bounds_wire_output_and_window() -> Result<()> {
    use std::io::Write;
    let temp = tempfile::tempdir()?;
    let (site, api) = Site::local(temp.path()).await?;
    let path = "/api/v1/client/manifest?channel=testing";
    let read = async |fields: &str, body: &[u8], limit| -> Result<_> {
        let request = api
            .get("manifest")
            .query(&[("channel", "testing")])
            .header("Accept-Encoding", "zstd")
            .send();
        let (response, served) = tokio::join!(request, site.serve(path, None, 200, fields, body));
        served?;
        releases::metadata(response?, limit).await
    };
    let fields = "Content-Encoding: Zstd\r\n";
    let plain = vec![b'x'; (3 << 17) + 99];
    let packed = zstd::stream::encode_all(plain.as_slice(), 1)?;
    let n = plain.len();
    assert_eq!(read(fields, &packed, n).await?, plain);
    assert!(read(fields, &[], n).await.is_err());
    assert!(read(fields, &packed, n - 1).await.is_err());
    assert!(read(fields, &packed[..packed.len() - 1], n).await.is_err());
    let tiny = zstd::stream::encode_all(&b"x"[..], 1)?;
    assert!(read(fields, &tiny, 1).await.is_err());
    let mut encoder = zstd::stream::Encoder::new(Vec::new(), 1)?;
    encoder.window_log(24)?;
    encoder.write_all(&plain)?;
    let wide = encoder.finish()?;
    assert_eq!(zstd::stream::decode_all(wide.as_slice())?, plain);
    assert!(read(fields, &wide, n).await.is_err());
    for bad in [
        "Content-Encoding: gzip\r\n",
        "Content-Encoding: zstd, zstd\r\n",
        "Content-Encoding: zstd\r\nContent-Encoding: identity\r\n",
    ] {
        assert!(read(bad, &packed, n).await.is_err());
    }
    let mut more = packed.clone();
    more.extend_from_slice(&tiny);
    assert_eq!(read(fields, &more, n + 1).await?, vec![b'x'; n + 1]);
    assert!(read(fields, &more, n).await.is_err());
    more.truncate(packed.len() + 1);
    assert!(read(fields, &more, n).await.is_err());
    // End a frame exactly on a full output buffer, then force a block
    // boundary inside the buffer and split the checksum across HTTP chunks.
    let size = 128 << 10;
    for len in [size, size * 2, size * 2 + 1] {
        let mut encoder = zstd::stream::Encoder::new(Vec::new(), 1)?;
        encoder.include_checksum(true)?;
        encoder.write_all(&plain[..13])?;
        encoder.flush()?;
        encoder.write_all(&plain[13..len])?;
        let mut data = encoder.finish()?;
        assert_eq!(read(fields, &data, len).await?, plain[..len]);
        *data.last_mut().unwrap() ^= 1;
        assert!(read(fields, &data, len).await.is_err());
    }
    Ok(())
}

#[tokio::test]
async fn signed_manifest_over_zstd() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (site, mut api) = Site::local(temp.path()).await?;
    let key = gwp::public(include_str!("../../../gwp/vectors/v1/sign.pub"))?;
    api.trust.manifest_keys = vec![hex::encode(key.as_bytes())];
    let raw = include_bytes!("../../../gwp/vectors/v1/raw.envelope.json");
    let path = "/api/v1/client/manifest?channel=development";
    let request = || api.manifest("development");
    let (response, served) = tokio::join!(request(), site.compressed(path, raw));
    served?;
    assert_eq!(response?.unwrap().1.generation, 1);
    let mut invalid: Envelope = serde_json::from_slice(raw)?;
    invalid.signature = "00".repeat(64);
    let bad = serde_json::to_vec(&invalid)?;
    let (response, served) = tokio::join!(request(), site.compressed(path, &bad));
    served?;
    assert!(response.is_err());
    // A server without compression still returns the signed body.
    let (response, served) = tokio::join!(request(), site.reply(path, None, 200, None, raw));
    served?;
    assert_eq!(response?.unwrap().1.generation, 1);
    // An encoded error or a broken proxy body must preserve the status.
    for code in [401, 403, 409, 429] {
        let headers = "Content-Encoding: zstd\r\nRetry-After: 12\r\n";
        let (response, served) =
            tokio::join!(request(), site.serve(path, None, code, headers, b"broken"));
        served?;
        let err = response.unwrap_err();
        assert_eq!(http_status(&err), Some(code));
        assert_eq!(
            retry_after(&err),
            (code == 429).then_some(Duration::from_secs(12))
        );
    }
    Ok(())
}

#[tokio::test]
async fn project_cards_need_a_matching_session_and_strong_etag() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (site, mut api) = Site::local(temp.path()).await?;
    let path = "/api/v2/projects";
    let empty = ProjectDirectory::default();
    let cards = ProjectDirectory::legacy().projects;
    let body = serde_json::to_vec(&json!({"schema": 2, "projects": cards}))?;
    let tag = format!("\"{}\"", digest(&body));
    let (reply, served) = tokio::join!(
        api.projects(&empty),
        site.reply(path, None, 200, Some(&tag), &body)
    );
    served?;
    let previous = reply?;
    let (reply, served) = tokio::join!(
        api.projects(&previous),
        site.reply(path, Some(&tag), 304, Some(&tag), &[])
    );
    served?;
    assert_eq!(reply?.projects, cards);
    for bad in [
        format!("W/{tag}"),
        format!("\"{}\"", digest("other")),
        format!("{tag}\r\nETag: {tag}"),
        format!("{tag}, {tag}"),
    ] {
        let (reply, served) = tokio::join!(
            api.projects(&previous),
            site.reply(path, Some(&tag), 304, Some(&bad), &[])
        );
        served?;
        assert!(reply.is_err());
        let (reply, served) = tokio::join!(
            api.projects(&empty),
            site.reply(path, None, 200, Some(&bad), &body)
        );
        served?;
        assert!(reply?.etag.is_empty());
    }
    api.token = Zeroizing::new(random_id());
    let (reply, served) = tokio::join!(
        api.projects(&previous),
        site.reply(path, None, 304, Some(&tag), &[])
    );
    served?;
    assert!(reply.is_err());
    let (reply, served) = tokio::join!(
        api.projects(&previous),
        site.reply(path, None, 404, None, &[])
    );
    served?;
    assert_eq!(reply?.projects, cards);
    Ok(())
}

#[tokio::test]
async fn installed_manifest_still_requires_authorization() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let (site, mut api) = Site::local(root).await?;
    let key = gwp::public(include_str!("../../../gwp/vectors/v1/sign.pub"))?;
    api.trust.manifest_keys = vec![hex::encode(key.as_bytes())];
    let raw = include_bytes!("../../../gwp/vectors/v1/raw.envelope.json");
    let state = Active {
        transaction: random_id(),
        manifest: digest(raw),
        generation: 1,
        channel: "development".into(),
        ..Default::default()
    };
    let tag = format!("\"{}\"", state.manifest);
    let layout = crate::engine::profile(root)?;
    let file = root.join(format!("releases/{}.json", state.manifest));
    fs::write(layout.base.join("active.json"), serde_json::to_vec(&state)?)?;
    fs::write(&file, raw)?;
    let path = "/api/v1/client/manifest?channel=development";
    let request = || api.manifest("development");
    let (response, served) = tokio::join!(
        request(),
        site.reply(path, Some(&tag), 304, Some(&tag), &[])
    );
    served?;
    assert_eq!(response?.unwrap().1.generation, 1);
    let site_key = gwp::SigningKey::from_bytes(&[4; 32]);
    let mut m = serde_json::from_slice::<Envelope>(raw)?.verify(&[key], "development", 1)?;
    m.generation += 1;
    let changed = serde_json::to_vec(&Envelope::sign(&m, &site_key)?)?;
    let updated = format!("\"{}\"", digest(&changed));
    let mut rotated = api.clone();
    rotated
        .trust
        .manifest_keys
        .push(hex::encode(site_key.verifying_key().as_bytes()));
    let (response, served) = tokio::join!(
        rotated.manifest("development"),
        site.reply(path, Some(&tag), 200, Some(&updated), &changed)
    );
    served?;
    assert_eq!(response?.unwrap().1, m);
    assert_eq!(fs::read(&file)?, raw);
    for code in [401, 403, 409] {
        let (response, served) =
            tokio::join!(request(), site.reply(path, Some(&tag), code, None, &[]));
        served?;
        assert_eq!(http_status(&response.unwrap_err()), Some(code));
    }
    // Older v1 returns the body without an ETag, even for an installed release.
    let (response, served) = tokio::join!(request(), site.reply(path, Some(&tag), 200, None, raw));
    served?;
    assert_eq!(response?.unwrap().1.generation, 1);
    let (response, served) = tokio::join!(
        request(),
        site.reply(path, Some(&tag), 304, Some("\"other\""), &[])
    );
    served?;
    assert!(response.is_err());
    // Other channels cannot learn the local fingerprint.
    let (response, served) = tokio::join!(
        api.manifest("testing"),
        site.reply(
            "/api/v1/client/manifest?channel=testing",
            None,
            404,
            None,
            &[]
        )
    );
    served?;
    assert!(response?.is_none());
    // A corrupted installation is repaired by one unconditional read.
    fs::write(&file, b"broken")?;
    let (response, served) = tokio::join!(request(), async {
        site.reply(path, Some(&tag), 304, Some(&tag), &[]).await?;
        site.compressed(path, raw).await
    });
    served?;
    assert_eq!(response?.unwrap().1.generation, 1);
    assert_eq!(fs::read(&file)?, b"broken"); // Only installation may replace the active file.
    fs::write(&file, raw)?;
    api.trust.manifest_keys.clear();
    let (response, served) = tokio::join!(api.manifest("development"), async {
        site.reply(path, Some(&tag), 304, Some(&tag), &[]).await?;
        site.reply(path, None, 200, Some(&tag), raw).await
    });
    served?;
    assert!(response.is_err());
    api.forget_login()?;
    assert!(api.manifest("development").await.is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "Go to Rust contract, generated in shared/test-catalog.ps1"]
async fn web_release_revalidation() -> Result<()> {
    #[derive(Deserialize)]
    struct Vector {
        assignment: Envelope,
        runtime: String,
        catalog: Envelope,
    }
    let path =
        PathBuf::from(std::env::var_os("GW_TEST_CATALOG_DIR").unwrap()).join("assignment.json");
    let vector: Vector = serde_json::from_slice(&fs::read(path)?)?;
    let home = tempfile::tempdir()?;
    let (site, mut api) = Site::local(home.path()).await?;
    let public = |v| {
        hex::encode(
            gwp::SigningKey::from_bytes(&[v; 32])
                .verifying_key()
                .as_bytes(),
        )
    };
    api.trust.manifest_keys = vec![public(9)];
    api.trust.package_keys = vec![public(7)];
    let server: Server = serde_json::from_value(json!({
        "id":"a", "address":"127.0.0.1:27015","state":"LOBBY","age":0,
        "channel":"testing", "generation":7
    }))?;
    let assignment = serde_json::to_vec(&vector.assignment)?;
    let tag = format!("\"{}\"", digest(&assignment));
    let catalog = serde_json::to_vec(&vector.catalog)?;
    let id = vector.catalog.payload_hash()?;
    let runtime = vector.runtime.as_bytes();
    let base = "/api/v2/projects/demo-world";
    let current = format!("{base}/assignment?server=a");
    let manifest = format!("{base}/manifest?server=a");
    let descriptor = format!("{base}/catalogs/{id}?server=a");
    let (response, served) = tokio::join!(api.project_release("demo-world", &server), async {
        site.reply(&current, None, 200, Some(&tag), &assignment)
            .await?;
        site.compressed(&manifest, runtime).await?;
        site.compressed(&descriptor, &catalog).await
    });
    served?;
    assert_eq!(response?.runtime_bytes(), runtime);
    // Listing the modules again should transfer no document bodies. The
    // cloned API represents the next call from a Tauri command.
    let next = api.clone();
    let (response, served) = tokio::join!(
        next.project_release("demo-world", &server),
        site.reply(&current, Some(&tag), 304, Some(&tag), &[])
    );
    served?;
    assert_eq!(response?.runtime_bytes(), runtime);
    let (response, served) = tokio::join!(
        next.project_release("demo-world", &server),
        site.reply(&current, Some(&tag), 304, None, &[])
    );
    served?;
    assert!(response.is_err());
    let mut other = next.clone();
    other.token = Zeroizing::new(random_id());
    let (response, served) = tokio::join!(
        other.project_release("demo-world", &server),
        site.reply(&current, None, 304, Some(&tag), &[])
    );
    served?;
    assert!(response.is_err());
    let mut changed = server.clone();
    changed.id = "b".into();
    let other_server = format!("{base}/assignment?server=b");
    let (response, served) = tokio::join!(
        next.project_release("demo-world", &changed),
        site.reply(&other_server, None, 403, None, &[])
    );
    served?;
    assert_eq!(http_status(&response.err().unwrap()), Some(403));
    changed = server.clone();
    changed.generation += 1;
    let (response, served) = tokio::join!(
        api.project_release("demo-world", &changed),
        site.reply(&current, None, 200, Some(&tag), &assignment)
    );
    served?;
    assert!(response.is_err(), "stale signed generation");
    let local_catalog = home
        .path()
        .join(format!("projects/demo-world/catalogs/{id}.json"));
    let mut bad = vector.catalog.clone();
    bad.signature = "00".repeat(64);
    fs::write(&local_catalog, serde_json::to_vec(&bad)?)?;
    let (response, served) = tokio::join!(api.project_release("demo-world", &server), async {
        site.reply(&current, Some(&tag), 304, Some(&tag), &[])
            .await?;
        site.reply(&descriptor, None, 200, None, &catalog).await
    });
    served?;
    assert_eq!(response?.runtime_bytes(), runtime);
    assert_eq!(fs::read(&local_catalog)?, catalog);
    fs::write(
        home.path()
            .join(format!("releases/{}.json", digest(runtime))),
        b"corrupt",
    )?;
    let (response, served) = tokio::join!(api.project_release("demo-world", &server), async {
        site.reply(&current, Some(&tag), 304, Some(&tag), &[])
            .await?;
        site.reply(&manifest, None, 200, None, runtime).await
    });
    served?;
    assert_eq!(response?.runtime_bytes(), runtime);
    let (response, served) = tokio::join!(
        api.project_release("demo-world", &server),
        site.reply(&current, Some(&tag), 409, None, &[])
    );
    served?;
    assert_eq!(http_status(&response.err().unwrap()), Some(409));
    api.trust.manifest_keys.clear();
    let (response, served) = tokio::join!(
        api.project_release("demo-world", &server),
        site.reply(&current, Some(&tag), 304, Some(&tag), &[])
    );
    served?;
    assert!(response.is_err());
    Ok(())
}
