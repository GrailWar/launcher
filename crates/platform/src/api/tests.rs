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
        let (mut socket, _) = timeout(Duration::from_secs(5), self.0.accept()).await??;
        let mut lines = BufReader::new(&mut socket).lines();
        assert_eq!(
            lines.next_line().await?.unwrap(),
            format!("GET {path} HTTP/1.1")
        );
        let mut validator = None;
        let mut authenticated = false;
        while let Some(line) = lines.next_line().await? {
            if line.is_empty() {
                break;
            }
            let (name, value) = line.split_once(": ").unwrap();
            if name.eq_ignore_ascii_case("if-none-match") {
                assert!(validator.replace(value.to_owned()).is_none());
            }
            if name.eq_ignore_ascii_case("authorization") {
                authenticated = value.strip_prefix("Bearer ").is_some_and(gwp::is_hash);
            }
        }
        assert!(authenticated);
        assert_eq!(validator.as_deref(), condition);
        let etag = tag.map(|t| format!("ETag: {t}\r\n")).unwrap_or_default();
        let headers = format!(
            "HTTP/1.1 {status} Test\r\n{etag}Connection: close\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        socket.write_all(headers.as_bytes()).await?;
        socket.write_all(body).await?;
        Ok(())
    }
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
        site.reply(path, None, 200, Some(&tag), raw).await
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
        site.reply(&manifest, None, 200, None, runtime).await?;
        site.reply(&descriptor, None, 200, None, &catalog).await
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
