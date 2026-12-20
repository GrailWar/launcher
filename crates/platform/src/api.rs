use crate::identity::{Device, random_id};
use anyhow::{Context, Result, bail, ensure};
use gw_session::{Trust, VERSION, seal, unseal};
use gwp::{Envelope, Manifest, digest};
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};
use url::Url;
use zeroize::Zeroizing;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PlayRight {
    pub kind: PlayKind,
    pub event: u64,
    #[serde(default)]
    pub title: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayKind {
    Admin,
    Gm,
    Participant,
}
impl PlayRight {
    pub fn valid(&self) -> bool {
        match self.kind {
            PlayKind::Participant => self.event > 0,
            PlayKind::Admin | PlayKind::Gm => self.event == 0,
        }
    }
}
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Server {
    pub id: String,
    #[serde(default, rename = "session_title")]
    pub name: String,
    pub address: String,
    pub state: String,
    pub age: u64,
    pub players: Option<u16>,
    pub capacity: Option<u16>,
    pub channel: String,
    #[serde(default)]
    pub generation: u64,
    #[serde(default)]
    pub play: Option<PlayRight>,
}
impl Server {
    pub fn online(&self) -> Option<gw_presence::Online> {
        if self.state == "OFFLINE" {
            return None;
        }
        gw_presence::Online::new(self.players?, self.capacity?, self.age)
    }
    pub fn available(&self) -> bool {
        self.age < 60 && matches!(self.state.as_str(), "LOBBY" | "GM_GAME")
    }
    pub fn joinable(&self) -> bool {
        self.available() && self.play.as_ref().is_some_and(PlayRight::valid)
    }
}
#[derive(Clone, Deserialize, Serialize)]
pub struct Post {
    pub kind: String,
    pub slug: String,
    pub title: String,
}
#[derive(Clone, Deserialize, Serialize)]
pub struct Bootstrap {
    pub protocol: u32,
    pub servers: Vec<Server>,
    pub news: Vec<Post>,
    pub discord: gw_presence::Config,
    pub maintenance: bool,
    pub dxvk: bool,
    pub cef: bool,
    pub gmod_builds: Option<Vec<String>>,
    pub disabled: Option<Vec<String>>,
    pub updater: String,
}
impl Bootstrap {
    pub fn select(&self, preferred: &str) -> Option<&Server> {
        let selected = self.servers.iter().find(|s| s.id == preferred);
        selected
            .filter(|s| s.joinable())
            .or_else(|| self.servers.iter().find(|s| s.joinable()))
            .or(selected)
            .or_else(|| self.servers.iter().find(|s| s.available()))
            .or_else(|| self.servers.first())
    }
    pub fn allow(&self, id: &str, build: &str) -> Result<&Server> {
        ensure!(!self.maintenance, "На сервере технические работы.");
        ensure!(
            self.gmod_builds
                .as_ref()
                .is_some_and(|list| list.iter().any(|b| b == build)),
            "Эта сборка Garry’s Mod ещё не разрешена сервером."
        );
        self.servers
            .iter()
            .find(|s| s.id == id && s.joinable())
            .context("Здесь нет подтверждённой игры или назначения. Обновите список серверов.")
    }
}
#[derive(Serialize, Deserialize, Clone)]
pub struct Profile {
    pub steam: String,
    pub name: String,
    pub scope: String,
    pub staff: bool,
}

#[derive(Deserialize, Serialize, Clone)]
pub struct Pairing {
    pub id: String,
    pub url: String,
    pub code: String,
    pub expires: u64,
}
#[derive(Deserialize)]
struct Exchange {
    pending: bool,
    token: Option<String>,
}
#[derive(Deserialize)]
pub struct Launch {
    pub id: String,
    pub ticket: String,
    pub expires: u64,
    pub keys: Option<Vec<String>>,
    #[serde(default)]
    pub ready: bool,
}
#[derive(Deserialize)]
pub struct Heartbeat {
    pub ready: bool,
    pub admitted: u64,
    pub expires: u64,
}

#[derive(Clone)]
pub struct Api {
    http: Client,
    pub trust: Trust,
    token: Zeroizing<String>,
    root: PathBuf,
    scope: String,
}
#[derive(Clone)]
pub struct Pending {
    pub data: Pairing,
    secret: Zeroizing<String>,
}
pub fn allowed_page(origin: &str, absolute: &str) -> Result<Url> {
    let u = Url::parse(absolute)?;
    let host = u.host_str().context("Отсутствует домен.")?;
    ensure!(
        u.scheme() == "https"
            && u.username().is_empty()
            && u.password().is_none()
            && u.port().is_none()
            && (host == Url::parse(origin)?.host_str().unwrap_or("")
                || host.ends_with(".grailwar.ru")),
        "Недоверенный адрес."
    );
    Ok(u)
}
async fn limited(mut response: Response, max: usize) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            chunk.len() <= max - body.len(),
            "Ответ сервера слишком большой."
        );
        body.extend_from_slice(&chunk)
    }
    Ok(body)
}
pub async fn checked(response: Response, max: usize) -> Result<Vec<u8>> {
    let code = response.status();
    if code.is_success() {
        return limited(response, max).await;
    }
    let problem = limited(response, 8192)
        .await
        .ok()
        .and_then(|v| serde_json::from_slice::<serde_json::Value>(&v).ok())
        .and_then(|v| {
            v["error"]
                .as_str()
                .filter(|s| s.len() < 512)
                .map(String::from)
        });
    bail!(
        "{}",
        problem.unwrap_or_else(|| format!("Сайт GrailWar вернул HTTP {}.", code.as_u16()))
    )
}
impl Api {
    pub fn new(root: &Path, scope: &str) -> Result<Self> {
        ensure!(
            matches!(scope, "launcher" | "publisher" | "builder"),
            "invalid scope"
        );
        let trust = Trust::load()?;
        let path = root.join(format!("{scope}.bin"));
        let token = if scope == "builder" {
            std::env::var("GW_BUILDER_TOKEN").unwrap_or_default()
        } else if path.exists() {
            unseal::<String>(&path).unwrap_or_default()
        } else {
            String::new()
        };
        let builder = Client::builder();
        #[cfg(test)]
        let builder = crate::loopback::loopback_tls!(builder);
        Ok(Self {
            http: builder
                .https_only(true)
                .user_agent(concat!("GrailWar/", env!("CARGO_PKG_VERSION")))
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(28))
                .build()?,
            trust,
            token: Zeroizing::new(token),
            root: root.to_path_buf(),
            scope: scope.into(),
        })
    }
    pub fn logged_in(&self) -> bool {
        !self.token.is_empty()
    }
    pub fn credential(&self) -> &str {
        &self.token
    }
    fn url(&self, path: &str) -> String {
        format!("{}/api/v1/client/{path}", self.trust.origin)
    }
    pub(crate) fn get(&self, path: &str) -> RequestBuilder {
        self.http
            .get(self.url(path))
            .bearer_auth(self.token.as_str())
    }
    pub(crate) fn post(&self, path: &str) -> RequestBuilder {
        self.http
            .post(self.url(path))
            .bearer_auth(self.token.as_str())
    }
    pub async fn json<T: DeserializeOwned>(&self, req: RequestBuilder) -> Result<T> {
        let response = req
            .send()
            .await
            .context("Не удалось связаться с grailwar.ru.")?;
        let b = checked(response, 2 * 1024 * 1024).await?;
        serde_json::from_slice(&b).context("Сайт вернул несовместимый ответ.")
    }
    pub fn account_key(&self) -> String {
        gwp::digest(self.credential())
    }
    fn server_request(&self, endpoint: &str) -> RequestBuilder {
        if self.logged_in() && self.scope == "launcher" {
            self.get(endpoint)
        } else {
            self.http.get(self.url(endpoint))
        }
    }
    pub async fn bootstrap(&self) -> Result<Bootstrap> {
        let v: Bootstrap = self.json(self.server_request("bootstrap")).await?;
        ensure!(v.protocol == crate::PROTOCOL, "Обновите GrailWar Launcher.");
        Ok(v)
    }
    pub async fn status(&self) -> Result<Vec<Server>> {
        self.json(
            self.server_request("status")
                .timeout(Duration::from_secs(7)),
        )
        .await
    }
    pub async fn pair(&self) -> Result<Pending> {
        let secret = Zeroizing::new(random_id());
        let data: Pairing = self
            .json(
                self.http
                    .post(self.url("pair"))
                    .json(&json!({"scope":self.scope,"verifier":digest(secret.as_bytes())})),
            )
            .await?;
        let url = allowed_page(&self.trust.origin, &data.url)?;
        ensure!(
            url.path() == "/client/confirm"
                && data.id.len() == 32
                && data.id.bytes().all(|b| b.is_ascii_hexdigit())
                && data.code == data.id[..8].to_uppercase()
                && url.query() == Some(&format!("id={}", data.id)),
            "Проверьте ссылку входа."
        );
        Ok(Pending { data, secret })
    }
    pub async fn exchange(&mut self, p: &Pending) -> Result<Option<Profile>> {
        let v: Exchange = self
            .json(
                self.http
                    .post(self.url("exchange"))
                    .json(&json!({"id":p.data.id,"secret":p.secret.as_str()})),
            )
            .await?;
        if v.pending {
            return Ok(None);
        }
        self.token = Zeroizing::new(
            v.token
                .filter(|t| gwp::is_hash(t))
                .context("Нет токена входа.")?,
        );
        let profile = self.me().await?;
        seal(&self.root.join(format!("{}.bin", self.scope)), &*self.token)?;
        Ok(Some(profile))
    }
    pub async fn me(&self) -> Result<Profile> {
        ensure!(self.logged_in(), "Войдите через Steam.");
        let v: Profile = self.json(self.get("me")).await?;
        ensure!(v.scope == self.scope, "Неверная область авторизации.");
        ensure!(
            v.scope != "publisher" || v.staff,
            "Публиковать контент могут только администраторы GrailWar."
        );
        Ok(v)
    }
    pub async fn logout(&mut self) -> Result<()> {
        let response = self
            .post("logout")
            .timeout(Duration::from_secs(5))
            .send()
            .await;
        self.token = Zeroizing::new(String::new());
        let p = self.root.join(format!("{}.bin", self.scope));
        if p.exists() {
            std::fs::remove_file(p)?;
        }
        if let Ok(r) = &response
            && r.status() == StatusCode::UNAUTHORIZED
        {
            return Ok(());
        }
        checked(
            response.context("Локальный выход выполнен. Не удалось отозвать сессию на сайте.")?,
            1024,
        )
        .await?;
        Ok(())
    }
    pub async fn register(&self, device: &Device) -> Result<String> {
        #[derive(Deserialize)]
        struct Reply {
            device: String,
        }
        let r: Reply = self.json(self.post("device").json(device)).await?;
        Ok(r.device)
    }
    pub async fn manifest(
        &self,
        channel: &str,
        generation: Option<u64>,
    ) -> Result<Option<(Envelope, Manifest)>> {
        ensure!(
            matches!(channel, "development" | "testing" | "production"),
            "Неизвестный канал."
        );
        let mut req = self.get("manifest").query(&[("channel", channel)]);
        if let Some(n) = generation {
            req = req.query(&[("generation", n)])
        }
        let r = req.send().await?;
        if r.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let env: Envelope = serde_json::from_slice(&checked(r, gwp::MAX_MANIFEST * 2).await?)?;
        let keys = self.trust.keys()?;
        ensure!(
            !keys.is_empty(),
            "В сборке отсутствует доверенный ключ выпусков GrailWar."
        );
        let m = env
            .verify(&keys, channel, generation.unwrap_or(1))
            .context("Проверка подписи манифеста не пройдена.")?;
        if let Some(n) = generation {
            ensure!(m.generation == n, "Получена другая версия.")
        }
        Ok(Some((env, m)))
    }
    pub async fn begin(
        &self,
        server: &Server,
        device: &str,
        m: &Manifest,
        env: &Envelope,
        build: &str,
        components: &BTreeMap<String, String>,
    ) -> Result<Launch> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        ensure!(
            server.joinable(),
            "На выбранном сервере нет подтверждённой игры или назначения."
        );
        let event = server
            .play
            .as_ref()
            .context("Нет допуска к серверу.")?
            .event;
        let hash = digest(STANDARD.decode(&env.payload)?);
        self.json(self.post("session").json(&json!({
            "device":device,"server":server.id,"event":event,"channel":m.channel,"generation":m.generation,
            "manifest":hash,"launcher":VERSION,"runtime":m.runtime,"build":build,"components":components
        }))).await
    }
    pub async fn heartbeat(&self, id: &str) -> Result<Heartbeat> {
        self.json(
            self.post("heartbeat")
                .timeout(Duration::from_secs(8))
                .json(&json!({"id":id})),
        )
        .await
    }
    pub async fn end(&self, id: &str) -> Result<()> {
        checked(
            self.post("end")
                .json(&json!({"id":id}))
                .timeout(Duration::from_secs(4))
                .send()
                .await?,
            1024,
        )
        .await?;
        Ok(())
    }
    pub async fn diagnostic(&self, code: &str) -> Result<()> {
        checked(
            self.post("diagnostic")
                .json(&json!({"code":code,"version":VERSION}))
                .send()
                .await?,
            1024,
        )
        .await?;
        Ok(())
    }
}
