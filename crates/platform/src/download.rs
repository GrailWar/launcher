use anyhow::{Context, Result, bail, ensure};
use futures_util::{StreamExt, TryStreamExt, stream};
use gwp::{Asset, file_hash_with, link};
use parking_lot::Mutex;
use reqwest::{
    Client, StatusCode,
    header::{CONTENT_RANGE, RANGE},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    fs,
    io::AsyncWriteExt,
    time::{Instant, sleep, sleep_until},
};
use tokio_util::sync::CancellationToken;
use url::Url;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Limits {
    pub connections: usize,
    pub kib_per_sec: u64,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            connections: 3,
            kib_per_sec: 0,
        }
    }
}
#[derive(Clone, Debug, Serialize, Default)]
pub struct Progress {
    pub phase: String,
    pub done: u64,
    pub total: u64,
    pub bytes_per_sec: u64,
    pub remaining: u64,
    pub eta_secs: Option<u64>,
}
pub type Reporter = Arc<dyn Fn(Progress) + Send + Sync>;
pub fn progress(phase: &str, done: u64, total: u64) -> Progress {
    Progress {
        phase: phase.to_string(),
        done,
        total,
        remaining: total.saturating_sub(done),
        ..Default::default()
    }
}
struct Meter {
    positions: HashMap<String, u64>,
    start: Instant,
    last: Instant,
    transferred: u64,
    total: u64,
}
impl Meter {
    fn update(&mut self, hash: &str, pos: u64, wire: u64, notify: &Reporter, force: bool) {
        self.positions.insert(hash.to_owned(), pos);
        self.transferred += wire;
        if !force && self.last.elapsed() < Duration::from_millis(180) {
            return;
        }
        self.last = Instant::now();
        let speed = (self.transferred as f64 / self.start.elapsed().as_secs_f64().max(0.25)) as u64;
        let done = self.positions.values().sum();
        let mut p = progress("download", done, self.total);
        p.bytes_per_sec = speed;
        p.eta_secs = (speed > 0).then(|| p.remaining.div_ceil(speed));
        notify(p)
    }
}
#[derive(Clone)]
pub struct Downloader {
    client: Client,
    limits: Limits,
    root: PathBuf,
    mirrors: Vec<String>,
    notify: Reporter,
    cancel: CancellationToken,
    next: Arc<Mutex<Instant>>,
}
fn allowed(url: &Url, mirrors: &[String]) -> bool {
    let Some(h) = url.host_str() else {
        return false;
    };
    #[cfg(test)]
    if h == "127.0.0.1" && url.scheme() == "http" {
        return true;
    }
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && (h == "github.com"
            || h.ends_with(".githubusercontent.com")
            || mirrors.iter().any(|m| m == h))
}
#[derive(Debug)]
pub struct DiskFull(u64);
impl std::fmt::Display for DiskFull {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Недостаточно места. Требуется ещё {} МиБ.",
            self.0.div_ceil(1024 * 1024)
        )
    }
}
impl std::error::Error for DiskFull {}
pub fn require_space(available: u64, needed: u64) -> Result<()> {
    let deficit = needed
        .saturating_add(32 * 1024 * 1024)
        .saturating_sub(available);
    if deficit != 0 {
        return Err(DiskFull(deficit).into());
    }
    Ok(())
}
impl Downloader {
    pub fn new(
        root: &Path,
        limits: Limits,
        mirrors: &[String],
        notify: Reporter,
        cancel: CancellationToken,
    ) -> Result<Self> {
        std::fs::create_dir_all(root)?;
        ensure!(!link(&root.symlink_metadata()?), "unsafe cache");
        let hosts = mirrors.to_vec();
        #[cfg(test)]
        let isolated = tests::OBJECT_PORT.try_with(|_| ()).is_ok();
        let client = Client::builder();
        #[cfg(test)]
        let client = client.no_proxy();
        let client = client
            .user_agent(concat!("GrailWar/", env!("CARGO_PKG_VERSION")))
            .redirect(reqwest::redirect::Policy::custom(move |attempt| {
                #[cfg(test)]
                if isolated {
                    return attempt.stop();
                }
                if attempt.previous().len() >= 6 || !allowed(attempt.url(), &hosts) {
                    attempt.error("недоверенный адрес перенаправления")
                } else {
                    attempt.follow()
                }
            }))
            .connect_timeout(Duration::from_secs(8))
            .read_timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            client,
            limits,
            root: root.to_owned(),
            mirrors: mirrors.into(),
            notify,
            cancel,
            next: Arc::new(Mutex::new(Instant::now())),
        })
    }
    async fn pace(&self, len: usize) {
        let rate = self.limits.kib_per_sec.min(1024 * 1024) * 1024;
        if rate == 0 {
            return;
        }
        let at = {
            let mut t = self.next.lock();
            *t = (*t).max(Instant::now()) + Duration::from_secs_f64(len as f64 / rate as f64);
            *t
        };
        sleep_until(at).await
    }
    /// The caller supplies only objects absent or invalid in the local verified cache.
    pub async fn fetch(&self, list: &[(Asset, String)]) -> Result<()> {
        let mut unique = BTreeMap::new();
        for (asset, ext) in list {
            #[cfg(test)]
            let loopback_asset = asset
                .urls
                .iter()
                .all(|u| u.starts_with("http://127.0.0.1:"));
            #[cfg(not(test))]
            let loopback_asset = false;
            if !loopback_asset {
                asset.validate()?;
            }
            ensure!(
                gwp::is_hash(&asset.sha256)
                    && matches!(ext.as_str(), "gwp" | "bin")
                    && !asset.urls.is_empty(),
                "Отсутствует адрес загрузки."
            );
            if let Some((previous, kind)) = unique.insert(&asset.sha256, (asset, ext)) {
                ensure!(
                    previous.size == asset.size && kind == ext,
                    "Противоречивое описание одного объекта."
                );
            }
        }
        let total = unique.values().try_fold(0u64, |n, (a, _)| {
            n.checked_add(a.size).context("size overflow")
        })?;
        let mut need = 0;
        let mut pos = HashMap::new();
        for (a, ext) in unique.values() {
            let tmp = self.root.join(format!("{}.{}.partial", a.sha256, ext));
            let have = partial_size(&tmp, a.size).await?;
            need += a.size - have;
            pos.insert(a.sha256.clone(), have);
        }
        require_space(fs2::available_space(&self.root)?, need)?;
        let meter = Arc::new(Mutex::new(Meter {
            positions: pos,
            start: Instant::now(),
            last: Instant::now(),
            transferred: 0,
            total,
        }));
        let jobs = stream::iter(unique.into_values().map(Ok::<_, anyhow::Error>))
            .try_for_each_concurrent(self.limits.connections.clamp(1, 8), |(asset, ext)| {
                self.one(asset, ext, meter.clone())
            });
        tokio::select! {
            biased;
            _=self.cancel.cancelled()=>bail!("Загрузка приостановлена. Данные сохранены для продолжения."),
            result=jobs=>result
        }
    }
    async fn one(&self, a: &Asset, ext: &str, meter: Arc<Mutex<Meter>>) -> Result<()> {
        let tmp = self.root.join(format!("{}.{ext}.partial", a.sha256));
        let dest = self.root.join(format!("{}.{ext}", a.sha256));
        let mut problem = String::new();
        let count = (a.urls.len() * 2).clamp(4, 12);
        for attempt in 0..count {
            let url = Url::parse(&a.urls[attempt % a.urls.len()])?;
            if !allowed(&url, &self.mirrors) {
                problem = "Недоверенный источник пакета.".into();
                continue;
            }
            let mut retry = Duration::from_millis(400 << attempt.min(5));
            match self.transfer(a, &url, &tmp, &meter, &mut retry).await {
                Ok(()) => {
                    let file =
                        gwp::safe_join(&self.root, &format!("{}.{ext}.partial", a.sha256), false)?;
                    let cancel = self.cancel.clone();
                    let actual = tokio::task::spawn_blocking(move || {
                        file_hash_with(file, |_| {
                            ensure!(!cancel.is_cancelled(), "Загрузка приостановлена.");
                            Ok(())
                        })
                    })
                    .await??;
                    if actual == a.sha256 && partial_size(&tmp, a.size).await? == a.size {
                        gwp::safe_join(&self.root, &format!("{}.{ext}", a.sha256), true)?;
                        fs::rename(&tmp, &dest).await?;
                        meter
                            .lock()
                            .update(&a.sha256, a.size, 0, &self.notify, true);
                        return Ok(());
                    }
                    fs::remove_file(&tmp).await?;
                    problem = "SHA-256 не совпадает.".into()
                }
                Err(err) => {
                    problem = format!("{err:#}");
                }
            }
            if attempt + 1 < count {
                sleep(retry).await
            }
        }
        if matches!(problem.as_str(), "HTTP 404" | "HTTP 410") {
            bail!("Игровые ресурсы временно недоступны. Повторите загрузку позже.");
        }
        bail!("Не удалось загрузить игровые ресурсы. {problem}")
    }
    async fn transfer(
        &self,
        a: &Asset,
        url: &Url,
        tmp: &Path,
        meter: &Mutex<Meter>,
        delay: &mut Duration,
    ) -> Result<()> {
        let mut pos = partial_size(tmp, a.size).await?;
        meter.lock().update(&a.sha256, pos, 0, &self.notify, true);
        if pos == a.size {
            return Ok(());
        }
        let target = url.clone();
        #[cfg(test)]
        let target = tests::transport_target(target)?;
        let mut req = self
            .client
            .get(target)
            .header("Accept-Encoding", "identity");
        if pos > 0 {
            req = req.header(RANGE, format!("bytes={pos}-"));
        }
        let res = req.send().await.map_err(|e| e.without_url())?;
        match res.status() {
            StatusCode::PARTIAL_CONTENT => {
                let expected = format!("bytes {pos}-{}/{}", a.size - 1, a.size);
                ensure!(
                    res.headers()
                        .get(CONTENT_RANGE)
                        .and_then(|v| v.to_str().ok())
                        == Some(expected.as_str()),
                    "Сервер вернул неверный диапазон."
                );
            }
            StatusCode::OK => pos = 0,
            StatusCode::RANGE_NOT_SATISFIABLE if pos > 0 => {
                fs::remove_file(tmp).await?;
                bail!("Требуется перезапуск загрузки.")
            }
            code => {
                if let Some(secs) = res
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<u64>().ok())
                {
                    *delay = Duration::from_secs(secs.clamp(1, 120))
                }
                bail!("HTTP {}", code.as_u16())
            }
        }
        ensure!(
            res.content_length().is_none_or(|n| n == a.size - pos),
            "Неверный размер объекта."
        );
        let mut f = open_partial(tmp, pos)?;
        let mut stream = res.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| e.without_url())?;
            ensure!(
                chunk.len() as u64 <= a.size - pos,
                "Объект больше заявленного размера."
            );
            self.pace(chunk.len()).await;
            f.write_all(&chunk).await?;
            pos += chunk.len() as u64;
            meter
                .lock()
                .update(&a.sha256, pos, chunk.len() as u64, &self.notify, false);
        }
        f.flush().await?;
        f.sync_all().await?;
        ensure!(pos == a.size, "Получена только часть файла.");
        Ok(())
    }
}
// A network round trip separates the Range request from the write. Open
// without truncation and verify the actual handle before changing any bytes.
fn open_partial(path: &Path, pos: u64) -> Result<fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).append(pos > 0).create(pos == 0);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        };
        options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ);
    }
    let parent = path.parent().context("Нет каталога объектов.")?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .context("Неверное имя объекта.")?;
    gwp::safe_join(parent, name, true)?;
    let f = options.open(path)?;
    let meta = f.metadata()?;
    ensure!(
        meta.is_file() && !link(&meta) && (pos == 0 || meta.len() == pos),
        "Изменился частичный файл."
    );
    require_single_link(&f)?;
    if pos == 0 {
        f.set_len(0)?;
    }
    Ok(fs::File::from_std(f))
}

pub(crate) fn require_single_link(f: &std::fs::File) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the file owns a live handle for the duration of this call.
        ensure!(
            unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut info) } != 0
                && info.nNumberOfLinks == 1,
            "Недопустимая жёсткая ссылка в управляемом каталоге."
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            f.metadata()?.nlink() == 1,
            "Недопустимая жёсткая ссылка в управляемом каталоге."
        );
    }
    Ok(())
}
async fn partial_size(tmp: &Path, size: u64) -> Result<u64> {
    match fs::symlink_metadata(tmp).await {
        Ok(m) => {
            ensure!(m.is_file() && !link(&m), "unsafe partial file");
            if m.len() > size {
                fs::remove_file(tmp).await?;
                Ok(0)
            } else {
                Ok(m.len())
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e.into()),
    }
}
#[cfg(test)]
pub(crate) mod tests;
