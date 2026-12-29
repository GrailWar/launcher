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

fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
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
        let verifier = digest(secret.as_bytes());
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
        if !login {
            ensure!(v.token.is_none(), "Неожиданная смена сессии.");
            let profile = self.me().await?;
            ensure!(
                profile.valid_account(self.provider)
                    && profile.providers.contains(&p.provider) == (p.action == AccountAction::Link),
                "Список привязок изменился. Обновите профиль."
            );
            return Ok(Some(profile));
        }
        let mut candidate = self.clone();
        candidate.provider = p.provider;
        candidate.token = Zeroizing::new(
            v.token
                .filter(|t| gwp::is_hash(t))
                .context("Нет токена входа.")?,
        );
        let profile = candidate.me().await?;
        candidate.save_login(&profile)?;
        *self = candidate;
        Ok(Some(profile))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
