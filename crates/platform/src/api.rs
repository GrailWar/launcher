use crate::catalog::{Assignment, CONTENT, MAX_ASSIGNMENT, VerifiedBuild, channel_valid};
use crate::identity::{Device, random_id};
use crate::install::Installed;
use anyhow::{Context, Result, bail, ensure};
use gw_session::{Trust, VERSION, seal, unseal};
use gwp::{Envelope, Manifest, digest};
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use url::Url;
use zeroize::Zeroizing;

mod accounts;
pub use accounts::{AccountAction, Provider};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ProjectCard {
    pub project_id: String,
    pub game_id: String,
    pub adapter_id: String,
    pub name: String,
    pub game_name: String,
    pub state: String,
    pub revision: u64,
    pub cover: String,
    #[serde(default)]
    pub cover_url: Option<String>,
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub channels: Vec<String>,
}

impl ProjectCard {
    pub fn cover_hash(&self) -> Option<&str> {
        self.cover_url
            .as_deref()?
            .strip_prefix(CONTENT)?
            .strip_prefix("artwork/")?
            .strip_suffix(".webp")
            .filter(|h| gwp::is_hash(h))
    }
    fn valid(&self) -> bool {
        let label = |s: &str| {
            !s.trim().is_empty() && s.chars().count() <= 96 && !s.chars().any(char::is_control)
        };
        crate::projects::valid_project(&self.project_id)
            && gwp::valid_id(&self.game_id)
            && gwp::valid_id(&self.adapter_id)
            && label(&self.name)
            && label(&self.game_name)
            && self.revision > 0
            && matches!(self.state.as_str(), "active" | "preview" | "maintenance")
            && self.channels.len() <= 3
            && self.channels.iter().all(|c| channel_valid(c))
            && self.capabilities.len() <= 16
            && self.capabilities.iter().all(|s| gwp::valid_id(s))
    }
}

#[derive(Clone, Default)]
pub struct ProjectDirectory {
    pub projects: Vec<ProjectCard>,
    etag: String,
    account: String,
}
impl ProjectDirectory {
    /// Also used while waiting for the first authenticated directory and by
    /// older v1 servers which have no /api/v2/projects route.
    pub fn legacy() -> Self {
        Self {
            projects: vec![ProjectCard {
                project_id: crate::catalog::LEGACY_PROJECT.into(),
                game_id: "gmod".into(),
                adapter_id: "gmod".into(),
                name: "GrailWar".into(),
                game_name: "Garry’s Mod".into(),
                state: "active".into(),
                revision: 1,
                cover: "grailwar".into(),
                cover_url: None,
                channels: vec![],
                capabilities: vec!["legacy".into(), "workshop".into(), "preload".into()],
            }],
            ..Self::default()
        }
    }
}
#[derive(Deserialize)]
struct ProjectList {
    schema: u32,
    projects: Vec<ProjectCard>,
}
#[derive(Deserialize)]
struct ServerList {
    schema: u32,
    project_id: String,
    servers: Vec<Server>,
}

pub enum PublicationRequest<'a> {
    Info,
    Catalog,
    Build,
    Candidate(&'a str),
}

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
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Profile {
    pub steam: String,
    pub name: String,
    pub scope: String,
    pub staff: bool,
    #[serde(default)]
    schema: u8,
    #[serde(default)]
    pub account_id: String,
    #[serde(default)]
    pub provider: Provider,
    #[serde(default)]
    pub providers: Vec<Provider>,
    #[serde(default)]
    pub links_enabled: bool,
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
    provider: Provider,
    legacy_publisher: bool,
}
// Old clients sealed just a token. Only a successful /me response can migrate
// an unscoped token into a permanent offline Publisher login.
#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum LocalLogin {
    Scoped {
        scope: String,
        token: String,
        #[serde(default)]
        provider: Provider,
    },
    Legacy(String),
}
#[derive(Clone)]
pub struct Pending {
    pub data: Pairing,
    secret: Zeroizing<String>,
    provider: Provider,
    action: AccountAction,
    owner: String,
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
pub(crate) async fn limited(mut response: Response, max: usize) -> Result<Vec<u8>> {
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
#[derive(Debug)]
struct ResponseError(StatusCode, String, Option<Duration>);
impl std::fmt::Display for ResponseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.1)
    }
}
impl std::error::Error for ResponseError {}
pub fn http_status(error: &anyhow::Error) -> Option<u16> {
    error.downcast_ref::<ResponseError>().map(|e| e.0.as_u16())
}
/// Web Core uses integer seconds for its 429 responses. Only act on a bounded
/// explicit hint; callers decide whether their operation may be repeated.
pub fn retry_after(error: &anyhow::Error) -> Option<Duration> {
    error.downcast_ref::<ResponseError>()?.2
}
pub fn network_error(error: &anyhow::Error) -> bool {
    error.downcast_ref::<reqwest::Error>().is_some()
        || http_status(error).is_some_and(|s| s == 429 || s >= 500)
}
pub async fn checked(response: Response, max: usize) -> Result<Vec<u8>> {
    let code = response.status();
    if code.is_success() {
        return limited(response, max).await;
    }
    let wait = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|n| code == StatusCode::TOO_MANY_REQUESTS && (1..=60).contains(n))
        .map(Duration::from_secs);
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
    Err(ResponseError(
        code,
        problem.unwrap_or_else(|| format!("Сайт GrailWar вернул HTTP {}.", code.as_u16())),
        wait,
    )
    .into())
}
impl Api {
    pub fn new(root: &Path, scope: &str) -> Result<Self> {
        ensure!(matches!(scope, "launcher" | "publisher"), "invalid scope");
        let trust = Trust::load()?;
        let path = root.join(format!("{scope}.bin"));
        let (token, provider, legacy_publisher) = match unseal::<LocalLogin>(&path) {
            Ok(LocalLogin::Scoped {
                scope: saved,
                token,
                provider,
            }) if saved == scope
                && gwp::is_hash(&token)
                && (scope == "launcher" || provider == Provider::Steam) =>
            {
                (token, provider, false)
            }
            Ok(LocalLogin::Legacy(token)) if gwp::is_hash(&token) => {
                (token, Provider::Steam, scope == "publisher")
            }
            _ => (String::new(), Provider::Steam, false),
        };
        let builder = Client::builder();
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
            provider,
            legacy_publisher,
        })
    }
    pub fn logged_in(&self) -> bool {
        !self.token.is_empty() && !self.legacy_publisher
    }
    pub async fn resume_publisher(&mut self) -> Result<bool> {
        ensure!(self.scope == "publisher", "Неверная область авторизации.");
        if self.legacy_publisher {
            let profile = self.me().await.context(
                "Для переноса старой сессии один раз подключитесь к сайту или войдите заново.",
            )?;
            self.save_login(&profile)?;
        }
        Ok(self.logged_in())
    }
    fn save_login(&mut self, profile: &Profile) -> Result<()> {
        ensure!(
            profile.scope == self.scope
                && profile.provider == self.provider
                && (self.provider == Provider::Steam
                    || (self.scope == "launcher" && profile.valid_account(self.provider)))
                && (self.scope != "publisher" || profile.staff)
                && gwp::is_hash(&self.token),
            "Нет подтверждённого доступа к приложению."
        );
        #[derive(Serialize)]
        struct Login<'a> {
            scope: &'a str,
            token: &'a str,
            #[serde(skip_serializing_if = "Provider::is_steam")]
            provider: Provider,
        }
        seal(
            &self.root.join(format!("{}.bin", self.scope)),
            &Login {
                scope: &self.scope,
                token: &self.token,
                provider: self.provider,
            },
        )?;
        self.legacy_publisher = false;
        Ok(())
    }
    fn url(&self, path: &str) -> String {
        format!("{}/api/v1/client/{path}", self.trust.origin)
    }
    pub(crate) fn get(&self, path: &str) -> RequestBuilder {
        self.legacy_request(reqwest::Method::GET, path)
    }
    pub(crate) fn post(&self, path: &str) -> RequestBuilder {
        self.legacy_request(reqwest::Method::POST, path)
    }
    fn legacy_request(&self, method: reqwest::Method, path: &str) -> RequestBuilder {
        let r = self.http.request(method, self.url(path));
        if self.provider == Provider::Steam {
            r.bearer_auth(self.token.as_str())
        } else {
            r
        }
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
        gwp::digest(self.token.as_bytes())
    }
    pub(crate) fn v2(&self, method: reqwest::Method, path: &str) -> RequestBuilder {
        let r = self
            .http
            .request(method, format!("{}/api/v2/{path}", self.trust.origin));
        if self.logged_in() {
            r.bearer_auth(self.token.as_str())
        } else {
            r
        }
    }
    pub async fn projects(&self, previous: &ProjectDirectory) -> Result<ProjectDirectory> {
        let mut r = self
            .v2(reqwest::Method::GET, "projects")
            .timeout(Duration::from_secs(8));
        let account = self.account_key();
        let conditional = previous.account == account && !previous.etag.is_empty();
        if conditional {
            r = r.header(reqwest::header::IF_NONE_MATCH, &previous.etag);
        }
        let response = r.send().await?;
        if self.scope == "launcher" && response.status() == StatusCode::NOT_FOUND {
            return Ok(ProjectDirectory::legacy());
        }
        if conditional && response.status() == StatusCode::NOT_MODIFIED {
            return Ok(previous.clone());
        }
        let etag = response
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .filter(|s| s.len() <= 80)
            .unwrap_or_default()
            .to_owned();
        let mut body: ProjectList = serde_json::from_slice(&checked(response, 256 << 10).await?)?;
        let mut seen = std::collections::BTreeSet::new();
        ensure!(
            body.schema == 2
                && body.projects.len() <= 64
                && body
                    .projects
                    .iter()
                    .all(|p| p.valid() && seen.insert(&p.project_id)),
            "Получен несовместимый список проектов."
        );
        for p in &mut body.projects {
            if p.cover_hash().is_none() {
                p.cover_url = None
            }
            if !matches!(p.cover.as_str(), "grailwar" | "enua") {
                p.cover.clear()
            }
        }
        Ok(ProjectDirectory {
            projects: body.projects,
            etag,
            account,
        })
    }
    pub async fn project_servers(&self, id: &str) -> Result<Vec<Server>> {
        ensure!(crate::projects::valid_project(id), "Проверьте ID проекта.");
        let result: ServerList = self
            .json(
                self.v2(reqwest::Method::GET, &format!("projects/{id}/servers"))
                    .timeout(Duration::from_secs(8)),
            )
            .await?;
        let mut seen = std::collections::BTreeSet::new();
        ensure!(
            result.schema == 2
                && result.project_id == id
                && result.servers.len() <= 256
                && result.servers.iter().all(|s| gwp::valid_id(&s.id)
                    && s.id.len() <= 48
                    && seen.insert(&s.id)
                    && channel_valid(&s.channel)),
            "Некорректный список серверов."
        );
        Ok(result.servers)
    }

    // Keep the bearer inside this client. Only the private desktop application
    // obtains a token for the preparation endpoints. Activation is CMS-only.
    pub async fn publication<T: DeserializeOwned>(
        &self,
        project: &str,
        request: PublicationRequest<'_>,
        body: &impl Serialize,
    ) -> Result<T> {
        ensure!(
            self.logged_in()
                && self.scope == "publisher"
                && crate::projects::valid_project(project),
            "Нет доступа к проекту."
        );
        let resource = match request {
            PublicationRequest::Info => {
                return self
                    .json(self.v2(
                        reqwest::Method::GET,
                        &format!("projects/{project}/publication"),
                    ))
                    .await;
            }
            PublicationRequest::Catalog => "catalogs".into(),
            PublicationRequest::Build => "builds".into(),
            PublicationRequest::Candidate(c) if channel_valid(c) => {
                format!("channels/{c}/candidates")
            }
            _ => bail!("Неизвестный канал."),
        };
        self.json(
            self.v2(
                reqwest::Method::POST,
                &format!("projects/{project}/{resource}"),
            )
            .json(body),
        )
        .await
    }
    pub async fn project_release(&self, project: &str, server: &Server) -> Result<VerifiedBuild> {
        ensure!(
            self.steam_login()
                && crate::projects::valid_project(project)
                && gwp::valid_id(&server.id)
                && channel_valid(&server.channel)
                && server.generation > 0,
            "Нет доступного выпуска."
        );
        let get = |item: &str| {
            self.v2(reqwest::Method::GET, &format!("projects/{project}/{item}"))
                .query(&[("server", &server.id)])
        };
        let env: Envelope = serde_json::from_slice(
            &checked(get("assignment").send().await?, 2 * MAX_ASSIGNMENT).await?,
        )?;
        let assignment = Assignment::verify(
            &env,
            &self.trust,
            project,
            &server.channel,
            server.generation,
        )?;
        let cached = read_metadata(
            &self.root,
            &format!("releases/{}.json", assignment.runtime_envelope_sha256),
            2 * gwp::MAX_MANIFEST,
        )
        .filter(|bytes| digest(bytes) == assignment.runtime_envelope_sha256);
        let raw = match cached {
            Some(raw) => raw,
            None => checked(get("manifest").send().await?, 2 * gwp::MAX_MANIFEST).await?,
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
            let bytes = checked(
                get(&format!("catalogs/{catalog}")).send().await?,
                2 * gwp::MAX_CATALOG,
            )
            .await?;
            let descriptor: Envelope = serde_json::from_slice(&bytes)?;
            build.check_catalog(&self.trust, i, &descriptor)?;
            gw_session::atomic(&gwp::safe_join(&self.root, &rel, true)?, &bytes)?;
        }
        Ok(build)
    }
    fn server_request(&self, endpoint: &str) -> RequestBuilder {
        if self.steam_login() {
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
        self.begin_account(Provider::Steam, AccountAction::Login)
            .await
    }
    pub async fn me(&self) -> Result<Profile> {
        ensure!(!self.token.is_empty(), "Войдите в GrailWar.");
        if self.scope == "launcher" {
            let result = self
                .json::<Profile>(self.v2(reqwest::Method::GET, "me"))
                .await;
            match result {
                Ok(v) => {
                    ensure!(
                        v.valid_account(self.provider),
                        "Проверьте способ входа в профиль."
                    );
                    return Ok(v);
                }
                Err(e) if self.provider == Provider::Steam && http_status(&e) == Some(404) => (),
                Err(e) => return Err(e),
            }
        }
        let v: Profile = self.json(self.get("me")).await?;
        ensure!(
            v.scope == self.scope && v.provider == Provider::Steam,
            "Неверная область авторизации."
        );
        ensure!(
            v.scope != "publisher" || v.staff,
            "Для доступа к Publisher обратитесь к владельцу проекта."
        );
        Ok(v)
    }
    /// Delete only this application's local login, including when the site is offline.
    pub fn forget_login(&mut self) -> Result<()> {
        let p = self.root.join(format!("{}.bin", self.scope));
        if let Err(e) = std::fs::remove_file(p)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(e).context(
                "Не удалось удалить локальную сессию. Проверьте права на папку приложения.",
            );
        }
        self.token = Zeroizing::new(String::new());
        self.provider = Provider::Steam;
        self.legacy_publisher = false;
        Ok(())
    }
    pub async fn logout(&mut self) -> Result<()> {
        let request = match self.provider {
            Provider::Steam => self.post("logout"),
            Provider::Microsoft => self.v2(reqwest::Method::POST, "auth/logout"),
        };
        let response = request.timeout(Duration::from_secs(5)).send().await;
        self.forget_login()?;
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
        ensure!(self.steam_login(), "Для Garry’s Mod войдите через Steam.");
        #[derive(Deserialize)]
        struct Reply {
            device: String,
        }
        let r: Reply = self.json(self.post("device").json(device)).await?;
        Ok(r.device)
    }
    pub async fn manifest(&self, channel: &str) -> Result<Option<(Envelope, Manifest)>> {
        ensure!(
            self.provider == Provider::Steam,
            "Для Garry’s Mod войдите через Steam."
        );
        ensure!(
            matches!(channel, "development" | "testing" | "production"),
            "Неизвестный канал."
        );
        let r = self
            .get("manifest")
            .query(&[("channel", channel)])
            .send()
            .await?;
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
            .verify(&keys, channel, 1)
            .context("Проверка подписи манифеста не пройдена.")?;
        Ok(Some((env, m)))
    }
    pub async fn begin(
        &self,
        server: &Server,
        device: &str,
        installed: &Installed,
        build: &str,
    ) -> Result<Launch> {
        ensure!(
            installed.project() == crate::catalog::LEGACY_PROJECT,
            "Для этого проекта нужен проектный допуск."
        );
        let body = Self::gate_request(server, device, installed, build)?;
        self.json(self.post("session").json(&body)).await
    }
    pub(crate) fn gate_request(
        server: &Server,
        device: &str,
        installed: &Installed,
        build: &str,
    ) -> Result<serde_json::Value> {
        ensure!(
            server.joinable(),
            "На выбранном сервере нет подтверждённой игры или назначения."
        );
        let event = server
            .play
            .as_ref()
            .context("Нет допуска к серверу.")?
            .event;
        let m = &installed.manifest;
        let mut body = installed.selection.request(m, device, build);
        body["server"] = json!(server.id);
        body["event"] = event.into();
        body["launcher"] = VERSION.into();
        body["runtime"] = json!(m.runtime);
        body["build"] = build.into();
        body["components"] = json!(installed.components);
        Ok(body)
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
        ensure!(self.steam_login(), "Нет доступа к диагностике.");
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

fn read_metadata(root: &Path, rel: &str, max: usize) -> Option<Vec<u8>> {
    use std::io::Read;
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

#[cfg(all(test, windows))]
#[test]
fn publisher_dpapi_reopen_without_network() -> Result<()> {
    use futures_util::FutureExt;
    use std::fs;
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let file = root.join("publisher.bin");
    let token = random_id();
    let profile = Profile {
        scope: "publisher".into(),
        staff: true,
        steam: "76561198000000432".into(),
        name: "Test".into(),
        ..Default::default()
    };
    let mut first = Api::new(root, "publisher")?;
    assert!(!first.logged_in());
    first.token = Zeroizing::new(token.clone());
    assert!(
        first
            .save_login(&Profile {
                staff: false,
                ..profile.clone()
            })
            .is_err()
    );
    assert!(
        first
            .save_login(&Profile {
                scope: "launcher".into(),
                ..profile.clone()
            })
            .is_err()
    );
    assert!(!file.exists());
    first.save_login(&profile)?;
    drop(first);
    let mut protected = fs::read(&file)?;
    assert!(
        !protected
            .windows(token.len())
            .any(|v| v == token.as_bytes())
    );
    let mut reopened = Api::new(root, "publisher")?;
    // Must complete on the first poll, without even a Tokio network runtime.
    assert!(reopened.resume_publisher().now_or_never().unwrap()?);
    assert_eq!(reopened.account_key(), digest(&token));
    fs::copy(&file, root.join("launcher.bin"))?;
    assert!(!Api::new(root, "launcher")?.logged_in());
    reopened.forget_login()?;
    assert!(!reopened.logged_in() && !file.exists());
    assert!(!Api::new(root, "publisher")?.logged_in());
    let end = protected.len() - 1;
    protected[end] ^= 0x80;
    fs::write(&file, protected)?;
    assert!(!Api::new(root, "publisher")?.logged_in());
    seal(&file, &token)?;
    let mut old = Api::new(root, "publisher")?;
    assert!(old.legacy_publisher && !old.logged_in());
    old.save_login(&profile)?;
    assert!(Api::new(root, "publisher")?.logged_in());
    seal(&root.join("launcher.bin"), &token)?;
    assert!(Api::new(root, "launcher")?.logged_in());
    Ok(())
}
