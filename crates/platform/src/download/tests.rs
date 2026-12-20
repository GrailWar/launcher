use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::{io::AsyncReadExt, net::TcpListener};

async fn exercise(interrupt: bool, resume: bool) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}/file", listener.local_addr()?);
    let count = Arc::new(AtomicUsize::new(0));
    let server_count = count.clone();
    let task = tokio::spawn(async move {
        for _ in 0..if interrupt { 2 } else { 1 } {
            let (mut conn, _) = listener.accept().await.unwrap();
            let mut buf = [0; 2048];
            let n = conn.read(&mut buf).await.unwrap();
            let request = String::from_utf8_lossy(&buf[..n]).to_lowercase();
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
