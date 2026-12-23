use super::*;
use anyhow::{Context, Result, bail, ensure};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    time::timeout,
};

const MAX: usize = 64 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(3);

#[cfg(windows)]
pub(super) async fn connect() -> Option<tokio::net::windows::named_pipe::NamedPipeClient> {
    open_windows(r"\\?\pipe\discord-ipc-")
}
#[cfg(windows)]
fn open_windows(prefix: &str) -> Option<tokio::net::windows::named_pipe::NamedPipeClient> {
    use tokio::net::windows::named_pipe::ClientOptions;
    // SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION: the pipe cannot impersonate this process.
    (0..10).find_map(|n| {
        ClientOptions::new()
            .security_qos_flags(0x110000)
            .open(format!("{prefix}{n}"))
            .ok()
    })
}
#[cfg(unix)]
pub(super) async fn connect() -> Option<tokio::net::UnixStream> {
    let dir = ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "/tmp".into());
    for n in 0..10 {
        if let Ok(Ok(stream)) = timeout(
            Duration::from_millis(200),
            tokio::net::UnixStream::connect(dir.join(format!("discord-ipc-{n}"))),
        )
        .await
        {
            return Some(stream);
        }
    }
    None
}
async fn write(w: &mut (impl AsyncWrite + Unpin), op: u32, body: &Value) -> Result<()> {
    let mut frame = vec![0u8; 8];
    serde_json::to_writer(&mut frame, body)?;
    let len = frame.len() - 8;
    ensure!(len <= MAX, "oversize IPC payload");
    frame[..4].copy_from_slice(&op.to_le_bytes());
    frame[4..8].copy_from_slice(&(len as u32).to_le_bytes());
    timeout(IO_TIMEOUT, w.write_all(&frame)).await??;
    Ok(())
}

// Keep partial frames across select! cancellation, including fragmented pipe headers.
#[derive(Default)]
struct Decoder(Vec<u8>);
impl Decoder {
    async fn next(&mut self, r: &mut (impl AsyncRead + Unpin)) -> Result<(u32, Value)> {
        let mut buf = [0; 4096];
        loop {
            if self.0.len() >= 8 {
                let op = u32::from_le_bytes(self.0[0..4].try_into()?);
                let n = u32::from_le_bytes(self.0[4..8].try_into()?) as usize;
                ensure!(n <= MAX && op <= 4, "invalid IPC frame");
                if self.0.len() >= n + 8 {
                    let obj = if n == 0 {
                        Value::Null
                    } else {
                        serde_json::from_slice(&self.0[8..n + 8])?
                    };
                    self.0.drain(..n + 8);
                    return Ok((op, obj));
                }
            }
            let n = r.read(&mut buf).await?;
            ensure!(n != 0, "Discord disconnected");
            self.0.extend_from_slice(&buf[..n]);
        }
    }
}
fn command(n: u64, activity: Value) -> Value {
    json!({"cmd":"SET_ACTIVITY","args":{"pid":std::process::id(),"activity":activity},"nonce":n.to_string()})
}
pub(super) async fn serve(
    mut io: impl AsyncRead + AsyncWrite + Unpin,
    rx: &mut watch::Receiver<View>,
    status: &watch::Sender<Status>,
    app: &str,
) -> Result<()> {
    let mut decoder = Decoder::default();
    write(&mut io, 0, &json!({"v":1,"client_id":app})).await?;
    let (op, ready) = timeout(IO_TIMEOUT, decoder.next(&mut io))
        .await
        .context("Discord not ready")??;
    if op != 1 || ready["evt"] != "READY" {
        status.send_replace(Status::Rejected);
        bail!("Discord handshake rejected")
    }
    let mut last = Value::Null;
    let mut nonce = 0u64;
    let mut next = Instant::now();
    let mut pending = None;
    loop {
        let view = rx.borrow_and_update().clone();
        if !view.active() || view.config.application_id != app || rx.has_changed().is_err() {
            if nonce > 0 {
                let _ = timeout(
                    Duration::from_millis(300),
                    write(&mut io, 1, &command(nonce + 1, Value::Null)),
                )
                .await;
            }
            return Ok(());
        }
        let now = Instant::now();
        let activity = view.activity();
        let mut wake = now + Duration::from_secs(86400);
        if let Some(until) = view.online.map(|o| o.until).filter(|t| *t > now) {
            wake = until
        }
        if activity != last && pending.is_none() {
            if now >= next {
                nonce += 1;
                write(&mut io, 1, &command(nonce, activity.clone())).await?;
                last = activity;
                pending = Some(now + Duration::from_secs(10));
                next = now + Duration::from_secs(4);
            } else {
                wake = wake.min(next)
            }
        }
        if let Some(deadline) = pending {
            ensure!(now < deadline, "Discord acknowledgement timeout");
            wake = wake.min(deadline)
        }
        tokio::select! {
            _=rx.changed()=>(),
            _=sleep_until(wake)=>(),
            message=decoder.next(&mut io)=>{
                let (op,data)=message?;
                match op{
                    2=>bail!("closed by Discord"),
                    3=>write(&mut io,4,&data).await?,
                    1 if data["evt"]=="ERROR"=>{status.send_replace(Status::Rejected);bail!("Discord error")},
                    1 if data["cmd"]=="SET_ACTIVITY" && data["nonce"].as_str()==Some(nonce.to_string().as_str()) && data["evt"].is_null() && pending.is_some()=>{
                        pending=None;
                        status.send_replace(Status::Connected);
                    }
                    _=>()
                }
            }
        }
    }
}
#[cfg(test)]
mod lifecycle;
#[cfg(test)]
mod tests;
