use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::{
    io::AsyncReadExt,
    net::{TcpListener, TcpStream},
};

// Only the scoped installation test can redirect signed GitHub objects to
// the independent HTTPS fixture. Never rewrite the signed manifest itself.
tokio::task_local! {
    pub(crate) static OBJECT_PORT: std::num::NonZeroU16;
}

pub(super) fn transport_target(mut url: Url) -> Result<Url> {
    if let Ok(port) = OBJECT_PORT.try_with(|port| port.get()) {
        ensure!(
            url.as_str().starts_with(crate::catalog::CONTENT)
                && url.query().is_none()
                && url.fragment().is_none(),
            "unexpected object origin"
        );
        url.set_host(Some("127.0.0.1"))?;
        url.set_port(Some(port)).unwrap();
    }
    Ok(url)
}

#[tokio::test]
async fn fixture_preserves_the_signed_path_and_refuses_other_origins() -> Result<()> {
    let url = Url::parse(&format!("{}content/test.gwp", crate::catalog::CONTENT))?;
    OBJECT_PORT
        .scope(std::num::NonZeroU16::new(9443).unwrap(), async {
            let local = transport_target(url.clone()).unwrap();
            assert_eq!(
                local.origin().ascii_serialization(),
                "https://127.0.0.1:9443"
            );
            assert_eq!(local.path(), url.path());
            for other in [
                "https://github.com/other/test.gwp",
                "https://example.invalid/test.gwp",
                "http://127.0.0.1:1234/test.gwp",
                "https://github.com/GrailWar/content/releases/download/x/y.gwp?other",
            ] {
                assert!(transport_target(Url::parse(other).unwrap()).is_err());
            }
        })
        .await;
    assert_eq!(transport_target(url.clone())?, url);
    Ok(())
}

async fn request_headers(stream: &mut TcpStream) -> String {
    let mut buffer = [0; 4096];
    let mut used = 0;
    loop {
        let n = stream.read(&mut buffer[used..]).await.unwrap();
        assert!(n > 0, "missing or oversized request headers");
        used += n;
        if buffer[..used].ends_with(b"\r\n\r\n") {
            return String::from_utf8_lossy(&buffer[..used]).to_ascii_lowercase();
        }
    }
}

async fn exercise(interrupt: bool, resume: bool) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}/file", listener.local_addr()?);
    let count = Arc::new(AtomicUsize::new(0));
    let server_count = count.clone();
    let task = tokio::spawn(async move {
        for _ in 0..if interrupt { 2 } else { 1 } {
            let (mut conn, _) = listener.accept().await.unwrap();
            let request = request_headers(&mut conn).await;
            let i = server_count.fetch_add(1, Ordering::SeqCst);
            let reply = if i == 0 && interrupt {
                "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nabc"
            } else {
                assert!(request.contains("range: bytes=3-"), "{request}");
                if resume {
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 3-5/6\r\nContent-Length: 3\r\nConnection: close\r\n\r\ndef"
                } else {
                    "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nabcdef"
                }
            };
            conn.write_all(reply.as_bytes()).await.unwrap();
            conn.shutdown().await.unwrap();
        }
    });
    let sha = gwp::digest("abcdef");
    if !interrupt {
        fs::write(dir.path().join(format!("{sha}.gwp.partial")), b"abc").await?
    }
    let asset = Asset {
        size: 6,
        sha256: sha.clone(),
        urls: vec![url],
    };
    let d = Downloader::new(
        dir.path(),
        Limits::default(),
        &[],
        Arc::new(|_| {}),
        CancellationToken::new(),
    )?;
    d.fetch(&[(asset, "gwp".into())]).await?;
    task.await?;
    assert_eq!(
        fs::read(dir.path().join(format!("{sha}.gwp"))).await?,
        b"abcdef"
    );
    Ok(())
}
#[tokio::test]
async fn interruption_and_range() -> Result<()> {
    exercise(true, true).await
}
#[tokio::test]
async fn ignored_range_restarts() -> Result<()> {
    exercise(false, false).await
}

#[tokio::test]
async fn resume_rejects_changed_object() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let sha = gwp::digest("abcdef");
    let final_path = dir.path().join(format!("{sha}.gwp"));
    fs::write(dir.path().join(format!("{sha}.gwp.partial")), b"abc").await?;
    let server = TcpListener::bind(("127.0.0.1", 0)).await?;
    let asset = Asset {
        size: 6,
        sha256: sha.clone(),
        urls: vec![format!("http://{}/content", server.local_addr()?)],
    };
    let file = final_path.clone();
    let task = tokio::spawn(async move {
        for reply in [
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 3-5/6\r\nContent-Length: 3\r\nConnection: close\r\n\r\nxyz",
            "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nabcdef",
        ] {
            let (mut client, _) = server.accept().await.unwrap();
            let headers = request_headers(&mut client).await;
            assert_eq!(headers.contains("range: bytes=3-"), reply.contains("206"));
            assert!(!file.exists());
            client.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    let d = Downloader::new(
        dir.path(),
        Limits::default(),
        &[],
        Arc::new(|_| {}),
        CancellationToken::new(),
    )?;
    let mut changed = asset.clone();
    changed.size += 1;
    assert!(
        d.fetch(&[(asset.clone(), "gwp".into()), (changed, "gwp".into())])
            .await
            .is_err()
    );
    d.fetch(&[(asset, "gwp".into())]).await?;
    task.await?;
    assert_eq!(fs::read(final_path).await?, b"abcdef");
    Ok(())
}

#[tokio::test]
async fn cancel_during_request_leaves_partial_for_next_launch() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let sha = gwp::digest("abcdef");
    let partial = dir.path().join(format!("{sha}.gwp.partial"));
    let complete = dir.path().join(format!("{sha}.gwp"));
    fs::write(&partial, b"abc").await?;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let asset = Asset {
        sha256: sha,
        size: 6,
        urls: vec![format!("http://{}/content/one.gwp", listener.local_addr()?)],
    };
    let jobs = [(asset, "gwp".into())];
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let server = tokio::spawn(async move {
        for attempt in 0..2 {
            let (mut client, _) = listener.accept().await.unwrap();
            assert!(
                request_headers(&mut client)
                    .await
                    .contains("range: bytes=3-")
            );
            if attempt == 0 {
                stop.cancel();
            } else {
                client.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 3-5/6\r\nContent-Length: 3\r\nConnection: close\r\n\r\ndef").await.unwrap();
            }
        }
    });
    let download =
        |signal| Downloader::new(dir.path(), Limits::default(), &[], Arc::new(|_| {}), signal);
    let stopped = download(cancel)?.fetch(&jobs).await.unwrap_err();
    assert!(stopped.to_string().contains("приостановлена"));
    assert_eq!(fs::read(&partial).await?, b"abc");
    assert!(!complete.exists());
    download(CancellationToken::new())?.fetch(&jobs).await?;
    server.await?;
    assert_eq!(fs::read(complete).await?, b"abcdef");
    assert!(!partial.exists());
    Ok(())
}
#[test]
fn replaced_partial_cannot_modify_a_linked_file() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let user = dir.path().join("notes.txt");
    let partial = dir.path().join("map.gwp.partial");
    std::fs::write(&user, b"mine")?;
    std::fs::hard_link(&user, &partial)?;
    assert!(open_partial(&partial, 0).is_err());
    assert!(open_partial(&partial, 4).is_err());
    assert_eq!(std::fs::read(&user)?, b"mine");
    Ok(())
}

#[tokio::test]
async fn unavailable_release_preserves_previous_object_and_resumable_bytes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let original = dir.path().join(format!("{}.gwp", gwp::digest("working")));
    fs::write(&original, b"working").await?;
    let sha = gwp::digest("update");
    let partial = dir.path().join(format!("{sha}.gwp.partial"));
    fs::write(&partial, b"up").await?;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let asset = Asset {
        sha256: sha.clone(),
        size: 6,
        urls: vec![format!(
            "http://{}/content/updated.gwp",
            listener.local_addr()?
        )],
    };
    let task = tokio::spawn(async move {
        for _ in 0..4 {
            let (mut client, _) = listener.accept().await.unwrap();
            assert!(
                request_headers(&mut client)
                    .await
                    .contains("range: bytes=2-")
            );
            client
                .write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
        }
    });
    let d = Downloader::new(
        dir.path(),
        Limits::default(),
        &[],
        Arc::new(|_| {}),
        CancellationToken::new(),
    )?;
    let failure = d.fetch(&[(asset, "gwp".into())]).await.unwrap_err();
    assert!(failure.to_string().contains("временно недоступны"));
    task.await?;
    assert_eq!(fs::read(original).await?, b"working");
    assert_eq!(fs::read(partial).await?, b"up");
    assert!(!dir.path().join(format!("{sha}.gwp")).exists());
    Ok(())
}

#[tokio::test]
async fn replaced_release_does_not_overwrite_on_digest_mismatch() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let sha = gwp::digest("before");
    let target = dir.path().join(format!("{sha}.gwp"));
    fs::write(&target, b"before").await?;
    let asset = Asset {
        sha256: sha.clone(),
        size: 6,
        urls: vec![format!(
            "http://{}/content/resource.gwp",
            listener.local_addr()?
        )],
    };
    let task = tokio::spawn(async move {
        for _ in 0..4 {
            let (mut client, _) = listener.accept().await.unwrap();
            assert!(
                request_headers(&mut client)
                    .await
                    .starts_with("get /content/resource.gwp ")
            );
            client
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nafter!",
                )
                .await
                .unwrap();
        }
    });
    let d = Downloader::new(
        dir.path(),
        Limits::default(),
        &[],
        Arc::new(|_| {}),
        CancellationToken::new(),
    )?;
    assert!(d.fetch(&[(asset, "gwp".into())]).await.is_err());
    task.await?;
    assert_eq!(fs::read(target).await?, b"before");
    assert!(!dir.path().join(format!("{sha}.gwp.partial")).exists());
    Ok(())
}
#[test]
fn disk_and_origins() {
    assert!(require_space(1, 2).is_err());
    assert!(!allowed(
        &Url::parse("https://github.com.evil.test/file").unwrap(),
        &[]
    ));
    assert!(allowed(
        &Url::parse("https://release-assets.githubusercontent.com/file").unwrap(),
        &[]
    ));
}
