use super::*;
use reqwest::Method;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    #[default]
    Steam,
    Microsoft,
}

impl Provider {
    pub(super) fn is_steam(&self) -> bool {
        *self == Self::Steam
    }
    fn link_path(self, operation: &str) -> String {
        let name = match self {
            Self::Steam => "steam",
            Self::Microsoft => "microsoft",
        };
        format!("me/links/{name}/{operation}")
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccountAction {
    #[default]
    Login,
    Link,
    Unlink,
}

// A response can arrive after the player closes the browser confirmation.
// Only the matching live dialog may commit it. The webview never gets a token.
pub struct VerifiedExchange {
    id: String,
    owner: String,
    expires: u64,
    login: Option<Api>,
    profile: Profile,
}

impl VerifiedExchange {
    // Keep ownership of any fresh token until the protected file was written.
    // On failure the caller can release its account lock before revoking it.
    pub fn finish(&mut self, current: &mut Api, id: &str) -> Result<Profile> {
        ensure!(
            id == self.id
                && self.owner == current.account_key()
                && self.expires > gw_session::now()
                && self.profile.scope == current.scope,
            "Срок подтверждения истёк."
        );
        if let Some(login) = self.login.as_mut() {
            ensure!(
                login.root == current.root
                    && login.scope == current.scope
                    && login.trust.origin == current.trust.origin,
                "Учётная запись изменилась."
            );
            login.save_login(&self.profile)?;
        }
        if let Some(login) = self.login.take() {
            *current = login;
        }
        self.expires = 0;
        Ok(std::mem::take(&mut self.profile))
    }

    pub async fn discard(self) {
        // Never call logout() here: it also removes the active login file.
        // A link/unlink confirmation did not issue another session.
        if let Some(login) = self.login {
            let _ = login.revoke().await;
        }
    }
}

fn valid_id(id: &str) -> bool {
    crate::catalog::hex_id(id, 32)
}

fn providers_valid(providers: &[Provider], current: Provider) -> bool {
    matches!(providers, [p] if *p == current)
        || matches!(providers, [a, b] if a != b && providers.contains(&current))
}

impl Profile {
    pub(super) fn valid_account(&self, expected: Provider) -> bool {
        self.schema == 2
            && self.scope == "launcher"
            && self.provider == expected
            && valid_id(&self.account_id)
            && providers_valid(&self.providers, expected)
            && match expected {
                Provider::Steam => {
                    self.steam.len() == 17
                        && self
                            .steam
                            .parse::<u64>()
                            .is_ok_and(|s| (76561197960265729..=76561202255233023).contains(&s))
                }
                Provider::Microsoft => self.steam.is_empty() && !self.staff,
            }
    }
}

impl Pairing {
    fn valid(&self, origin: &str, legacy: bool) -> bool {
        let route = if legacy { "client" } else { "account" };
        valid_id(&self.id)
            && self.code == self.id[..8].to_ascii_uppercase()
            && self.url == format!("{origin}/{route}/confirm?id={}", self.id)
            && allowed_page(origin, &self.url).is_ok()
            && self.expires > gw_session::now()
            && self.expires <= gw_session::now() + 360
    }
}

impl Api {
    pub fn steam_login(&self) -> bool {
        self.logged_in() && self.scope == "launcher" && self.provider == Provider::Steam
    }

    fn public_auth(&self, method: Method, operation: &str) -> RequestBuilder {
        self.http.request(
            method,
            format!("{}/api/v2/auth/{operation}", self.trust.origin),
        )
    }

    pub async fn login_providers(&self) -> Result<Vec<Provider>> {
        if self.scope != "launcher" {
            return Ok(vec![Provider::Steam]);
        }
        #[derive(Deserialize)]
        struct Providers {
            schema: u8,
            providers: Vec<Provider>,
        }
        let req = self
            .public_auth(Method::GET, "providers")
            .timeout(Duration::from_secs(5));
        let result = self.json::<Providers>(req).await;
        match result {
            Ok(p) if p.schema == 2 && providers_valid(&p.providers, Provider::Steam) => {
                Ok(p.providers)
            }
            Err(e) if http_status(&e) != Some(404) => Err(e),
            _ => Ok(vec![Provider::Steam]),
        }
    }

    pub async fn begin_account(
        &self,
        provider: Provider,
        action: AccountAction,
    ) -> Result<Pending> {
        let login = action == AccountAction::Login;
        let legacy = login && provider == Provider::Steam;
        ensure!(
            legacy || self.scope == "launcher",
            "Этот способ входа недоступен."
        );
        ensure!(
            login || self.logged_in() && self.provider != provider,
            "Проверьте способ входа."
        );
        let secret = Zeroizing::new(random_id());
        let verifier = gwp::digest(secret.as_bytes());
        let request = if legacy {
            self.http
                .post(self.url("pair"))
                .json(&json!({"scope":self.scope,"verifier":verifier}))
        } else if login {
            self.public_auth(Method::POST, "pair")
                .json(&json!({"provider":provider,"verifier":verifier}))
        } else {
            self.v2(Method::POST, &provider.link_path("begin"))
                .json(&json!({"action":action,"verifier":verifier}))
        };
        let data: Pairing = self.json(request).await?;
        ensure!(
            data.valid(&self.trust.origin, legacy),
            "Проверьте ссылку входа."
        );
        Ok(Pending {
            data,
            secret,
            provider,
            action,
            owner: self.account_key(),
        })
    }

    pub async fn exchange(&mut self, p: &Pending) -> Result<Option<Profile>> {
        let Some(mut confirmation) = self.verify_exchange(p).await? else {
            return Ok(None);
        };
        let result = confirmation.finish(self, &p.data.id);
        if result.is_err() {
            confirmation.discard().await;
        }
        result.map(Some)
    }

    pub async fn verify_exchange(&self, p: &Pending) -> Result<Option<VerifiedExchange>> {
        let login = p.action == AccountAction::Login;
        let legacy = login && p.provider == Provider::Steam;
        ensure!(
            self.account_key() == p.owner
                && p.data.valid(&self.trust.origin, legacy)
                && (legacy || self.scope == "launcher"),
            "Срок подтверждения истёк."
        );
        let request = if legacy {
            self.http.post(self.url("exchange"))
        } else if login {
            self.public_auth(Method::POST, "exchange")
        } else {
            self.v2(Method::POST, &p.provider.link_path("complete"))
        };
        #[derive(Serialize)]
        struct Proof<'a> {
            id: &'a str,
            secret: &'a str,
        }
        let v: Exchange = self
            .json(request.json(&Proof {
                id: &p.data.id,
                secret: &p.secret,
            }))
            .await?;
        if v.pending {
            return Ok(None);
        }
        let confirmed = |login, profile| VerifiedExchange {
            id: p.data.id.clone(),
            owner: p.owner.clone(),
            expires: p.data.expires,
            login,
            profile,
        };
        if !login {
            ensure!(v.token.is_none(), "Неожиданная смена сессии.");
            let profile = self.me().await?;
            ensure!(
                profile.valid_account(self.provider)
                    && profile.providers.contains(&p.provider) == (p.action == AccountAction::Link),
                "Список привязок изменился. Обновите профиль."
            );
            return Ok(Some(confirmed(None, profile)));
        }
        let mut candidate = self.clone();
        candidate.provider = p.provider;
        candidate.assignment = Default::default();
        candidate.token = Zeroizing::new(
            v.token
                .filter(|t| gwp::is_hash(t))
                .context("Нет токена входа.")?,
        );
        ensure!(
            candidate.account_key() != p.owner,
            "Неожиданный токен входа."
        );
        let profile = match candidate.me().await {
            Ok(profile) => profile,
            Err(error) => {
                let _ = candidate.revoke().await;
                return Err(error);
            }
        };
        Ok(Some(confirmed(Some(candidate), profile)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[cfg(windows)]
    async fn cancelled_session_revokes_only_the_new_token() -> Result<()> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        let home = tempfile::tempdir()?;
        let site = TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = site.local_addr()?.port();
        let mut current = Api::loopback(home.path(), port, random_id())?;
        current.save_login(&Profile {
            scope: "launcher".into(),
            ..Default::default()
        })?;
        let file = home.path().join("launcher.bin");
        let before = std::fs::read(&file)?;
        for (provider, route) in [
            (Provider::Steam, "/api/v1/client/logout"),
            (Provider::Microsoft, "/api/v2/auth/logout"),
        ] {
            let fresh = random_id();
            let mut login = Api::loopback(home.path(), port, fresh.clone())?;
            login.provider = provider;
            let mut confirmation = VerifiedExchange {
                id: "11".repeat(16),
                owner: current.account_key(),
                expires: gw_session::now() + 300,
                login: Some(login),
                profile: Profile::default(),
            };
            if provider == Provider::Microsoft {
                // A failed protected write must leave the token available for
                // revocation. Keep the active Steam login on disk throughout.
                let id = confirmation.id.clone();
                confirmation.profile = Profile {
                    schema: 2,
                    scope: "launcher".into(),
                    provider,
                    providers: vec![provider],
                    account_id: "03".repeat(16),
                    ..Default::default()
                };
                let lock = std::os::windows::fs::OpenOptionsExt::share_mode(
                    std::fs::OpenOptions::new().read(true),
                    1,
                )
                .open(&file)?;
                assert!(confirmation.finish(&mut current, &id).is_err());
                drop(lock);
            }
            let receive = async {
                let (mut socket, _) =
                    tokio::time::timeout(Duration::from_secs(5), site.accept()).await??;
                let mut lines = BufReader::new(&mut socket).lines();
                let first = lines.next_line().await?.unwrap();
                assert_eq!(first, format!("POST {route} HTTP/1.1"));
                let mut tokens = 0;
                while let Some(line) = lines.next_line().await? {
                    if line.is_empty() {
                        break;
                    }
                    let (key, value) = line.split_once(": ").unwrap();
                    if key.eq_ignore_ascii_case("authorization") {
                        tokens += 1;
                        assert!(value.strip_prefix("Bearer ") == Some(fresh.as_str()));
                    }
                }
                assert_eq!(tokens, 1);
                socket
                    .write_all(b"HTTP/1.1 204 OK\r\nConnection: close\r\n\r\n")
                    .await?;
                Ok::<_, anyhow::Error>(())
            };
            let ((), served) = tokio::join!(confirmation.discard(), receive);
            served?;
            assert!(std::fs::read(&file)? == before);
            assert_eq!(
                Api::new(home.path(), "launcher")?.account_key(),
                current.account_key()
            );
        }
        Ok(())
    }

    #[test]
    #[cfg(windows)]
    fn only_a_current_browser_confirmation_can_replace_the_login() -> Result<()> {
        let home = tempfile::tempdir()?;
        let mut current = Api::new(home.path(), "launcher")?;
        let mut next = current.clone();
        next.token = Zeroizing::new(random_id());
        next.provider = Provider::Microsoft;
        let id = "11".repeat(16);
        let owner = current.account_key();
        let confirmation = |expires| VerifiedExchange {
            id: id.clone(),
            owner: owner.clone(),
            expires,
            login: Some(next.clone()),
            profile: Profile {
                schema: 2,
                scope: "launcher".into(),
                provider: Provider::Microsoft,
                providers: vec![Provider::Microsoft],
                account_id: "03".repeat(16),
                ..Default::default()
            },
        };
        let deadline = gw_session::now() + 300;
        drop(confirmation(deadline));
        assert!(
            confirmation(gw_session::now())
                .finish(&mut current, &id)
                .is_err()
        );
        assert!(
            confirmation(deadline)
                .finish(&mut current, &"22".repeat(16))
                .is_err()
        );
        let mut changed = current.clone();
        changed.token = Zeroizing::new(random_id());
        assert!(confirmation(deadline).finish(&mut changed, &id).is_err());
        let mut publisher = Api::new(home.path(), "publisher")?;
        assert!(confirmation(deadline).finish(&mut publisher, &id).is_err());
        assert!(!home.path().join("launcher.bin").exists());
        assert!(!home.path().join("publisher.bin").exists());
        assert!(!current.logged_in());
        let mut verified = confirmation(deadline);
        verified.finish(&mut current, &id)?;
        assert!(verified.login.is_none());
        assert!(verified.finish(&mut current, &id).is_err());
        assert_eq!(current.account_key(), next.account_key());
        assert_eq!(
            Api::new(home.path(), "launcher")?.account_key(),
            next.account_key()
        );
        assert!(confirmation(deadline).finish(&mut current, &id).is_err());
        Ok(())
    }

    #[test]
    fn approval_url_is_bound_to_login_kind_and_exact_site() {
        let origin = "https://grailwar.ru";
        let id = "ab".repeat(16);
        let mut link = Pairing {
            id: id.clone(),
            code: "ABABABAB".into(),
            url: format!("{origin}/account/confirm?id={id}"),
            expires: gw_session::now() + 300,
        };
        assert!(link.valid(origin, false));
        assert!(!link.valid(origin, true));
        for uri in [
            format!("https://other.grailwar.ru/account/confirm?id={id}"),
            format!("{origin}/account/confirm?id={id}&id={id}"),
            format!("{origin}/account/confirm?id={id}#fragment"),
        ] {
            link.url = uri;
            assert!(!link.valid(origin, false));
        }
        link.url = format!("{origin}/client/confirm?id={id}");
        assert!(link.valid(origin, true));
        link.expires = gw_session::now();
        assert!(!link.valid(origin, true));
    }

    #[test]
    #[cfg(windows)]
    fn protected_microsoft_token_stays_in_launcher_v2() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut client = Api::new(temp.path(), "launcher")?;
        let mut profile = Profile {
            schema: 2,
            scope: "launcher".into(),
            provider: Provider::Microsoft,
            providers: vec![Provider::Microsoft, Provider::Steam],
            account_id: "02".repeat(16),
            ..Default::default()
        };
        client.token = Zeroizing::new(random_id());
        client.provider = Provider::Microsoft;
        profile.staff = true;
        assert!(client.save_login(&profile).is_err());
        profile.staff = false;
        profile.steam = "76561198000000432".into();
        assert!(client.save_login(&profile).is_err());
        profile.steam.clear();
        client.save_login(&profile)?;
        let reopened = Api::new(temp.path(), "launcher")?;
        assert!(reopened.logged_in() && !reopened.steam_login());
        assert_eq!(client.account_key(), reopened.account_key());
        for request in [
            reopened.post("device"),
            reopened.get("me"),
            reopened.server_request("bootstrap"),
            reopened.public_auth(Method::POST, "pair"),
        ] {
            assert!(
                !request
                    .build()?
                    .headers()
                    .contains_key(reqwest::header::AUTHORIZATION)
            );
        }
        assert!(
            reopened
                .v2(Method::GET, "me")
                .build()?
                .headers()
                .contains_key(reqwest::header::AUTHORIZATION)
        );
        std::fs::copy(
            temp.path().join("launcher.bin"),
            temp.path().join("publisher.bin"),
        )?;
        assert!(!Api::new(temp.path(), "publisher")?.logged_in());
        Ok(())
    }
}
