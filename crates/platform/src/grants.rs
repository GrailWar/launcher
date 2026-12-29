//! A session keeps the project of the verified installation even when the
//! player navigates elsewhere. Only the original project uses the v1 routes.
use crate::{
    api::{Api, Heartbeat, Launch, Server, checked},
    catalog::{GMOD_ADAPTER_VERSION, LEGACY_PROJECT, channel_valid, hex_id},
    install::Installed,
    projects::valid_project,
};
use anyhow::{Context, Result, ensure};
use gw_session::{VERSION, now};
use reqwest::{Method, RequestBuilder};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use zeroize::{Zeroize, Zeroizing};

impl Drop for Launch {
    fn drop(&mut self) {
        self.ticket.zeroize();
        self.keys.zeroize();
    }
}

impl Launch {
    fn validate(self, at: u64) -> Result<Self> {
        ensure!(
            hex_id(&self.id, 32)
                && gwp::is_hash(&self.ticket)
                && self.expires > at
                && self.expires <= at + 360
                && self.keys.as_ref().is_none_or(|keys| {
                    keys.len() <= 64 && keys.iter().all(|key| gwp::is_hash(key))
                }),
            "Получен неверный или просроченный допуск."
        );
        Ok(self)
    }
}

#[derive(Deserialize)]
struct ProjectGrant {
    schema: u32,
    project_id: String,
    server: String,
    channel: String,
    generation: u64,
    build_id: String,
    manifest: String,
    adapter_id: String,
    adapter_version: u32,
    runtime: String,
    event: u64,
    #[serde(flatten)]
    launch: Launch,
}

impl ProjectGrant {
    fn validate(self, project: &str, request: &Value) -> Result<Launch> {
        ensure!(
            self.schema == 2
                && self.project_id == project
                && self.adapter_id == "gmod"
                && self.adapter_version == GMOD_ADAPTER_VERSION
                && request["server"] == self.server
                && request["channel"] == self.channel
                && request["generation"] == self.generation
                && request["build_id"] == self.build_id
                && request["manifest"] == self.manifest
                && request["runtime"] == self.runtime
                && request["event"] == self.event,
            "Допуск не соответствует выбранному серверу и установленному выпуску."
        );
        Ok(self.launch)
    }
}

#[derive(Deserialize)]
struct ProjectHeartbeat {
    id: String,
    project_id: String,
    #[serde(flatten)]
    state: Heartbeat,
}

impl ProjectHeartbeat {
    fn validate(self, project: &str, id: &str, at: u64) -> Result<Heartbeat> {
        let state = self.state;
        // The initial grant lasts five minutes. Admission replaces its expiry
        // with a 90-second lease; allow the same clock skew as the Runtime.
        let valid_lease = if state.admitted == 0 {
            state.expires <= at + 360
        } else {
            state.ready
                && state.admitted <= at + 60
                && state.admitted < state.expires
                && state.expires <= at + 150
        };
        ensure!(
            self.project_id == project && self.id == id && state.expires > at && valid_lease,
            "Игровая сессия изменилась или истекла."
        );
        Ok(state)
    }
}

impl Api {
    pub(crate) fn gate_request(
        server: &Server,
        device: &str,
        installed: &Installed,
        build: &str,
    ) -> Result<Value> {
        let m = &installed.manifest;
        ensure!(
            server.joinable()
                && gwp::valid_id(&server.id)
                && server.id.len() <= 48
                && channel_valid(&server.channel)
                && server.channel == m.channel
                && valid_project(installed.project()),
            "На выбранном сервере нет подтверждённой игры или назначения."
        );
        let event = server
            .play
            .as_ref()
            .context("Нет допуска к серверу.")?
            .event;
        let mut body = installed.selection.request(m, device, build);
        if installed.project() != LEGACY_PROJECT {
            ensure!(
                server.generation == m.generation
                    && m.generation > 0
                    && gwp::is_hash(installed.build_id())
                    && installed
                        .selection
                        .modules
                        .as_ref()
                        .is_some_and(|ids| !ids.is_empty()),
                "Сервер или выпуск изменился. Обновите список серверов."
            );
            body["adapter_id"] = "gmod".into();
            body["adapter_version"] = GMOD_ADAPTER_VERSION.into();
        }
        body["server"] = json!(server.id);
        body["event"] = event.into();
        body["launcher"] = VERSION.into();
        body["runtime"] = json!(m.runtime);
        body["build"] = build.into();
        body["components"] = json!(installed.components);
        Ok(body)
    }

    pub async fn begin(
        &self,
        server: &Server,
        device: &str,
        installed: &Installed,
        build: &str,
    ) -> Result<Launch> {
        ensure!(
            self.steam_login() && gwp::is_hash(device),
            "Проверьте вход в Steam и регистрацию устройства."
        );
        let project = installed.project();
        let body = Self::gate_request(server, device, installed, build)?;
        let req = if project == LEGACY_PROJECT {
            self.post("session")
        } else {
            self.v2(Method::POST, &format!("projects/{project}/sessions"))
        };
        let bytes = Zeroizing::new(checked(req.json(&body).send().await?, 16 << 10).await?);
        let grant = if project == LEGACY_PROJECT {
            serde_json::from_slice::<Launch>(&bytes)?
        } else {
            serde_json::from_slice::<ProjectGrant>(&bytes)?.validate(project, &body)?
        };
        grant.validate(now())
    }

    fn session_request(&self, project: &str, id: &str, action: &str) -> Result<RequestBuilder> {
        ensure!(
            self.steam_login()
                && valid_project(project)
                && hex_id(id, 32)
                && matches!(action, "heartbeat" | "end"),
            "Неверная сессия проекта."
        );
        Ok(if project == LEGACY_PROJECT {
            self.post(action).json(&json!({"id":id}))
        } else {
            self.v2(Method::POST, &format!("sessions/{id}/{action}"))
                .json(&json!({"project_id":project}))
        })
    }

    pub async fn heartbeat(&self, id: &str) -> Result<Heartbeat> {
        self.project_heartbeat(LEGACY_PROJECT, id).await
    }
    pub(crate) async fn project_heartbeat(&self, project: &str, id: &str) -> Result<Heartbeat> {
        let req = self
            .session_request(project, id, "heartbeat")?
            .timeout(Duration::from_secs(8));
        if project == LEGACY_PROJECT {
            return self.json(req).await;
        }
        let raw = checked(req.send().await?, 1024).await?;
        serde_json::from_slice::<ProjectHeartbeat>(&raw)?.validate(project, id, now())
    }
    pub async fn end(&self, id: &str) -> Result<()> {
        self.end_project(LEGACY_PROJECT, id).await
    }
    pub(crate) async fn end_project(&self, project: &str, id: &str) -> Result<()> {
        let request = self
            .session_request(project, id, "end")?
            .timeout(Duration::from_secs(4));
        checked(request.send().await?, 1024).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_grant_must_match_every_launch_binding() -> Result<()> {
        let request = json!({"channel":"testing","server":"srv","generation":1,"build_id":"12".repeat(32),
            "manifest":"34".repeat(32),"runtime":"0.1.1","event":123});
        let mut reply = request.clone();
        reply.as_object_mut().unwrap().extend(json!({
            "schema":2, "project_id":"snow", "adapter_id":"gmod","adapter_version":1,
            "id":"22".repeat(16),"ticket":"aa".repeat(32),"keys":[],"ready":true,"expires":now()+300
        }).as_object().unwrap().clone());
        let decode = |body: Value| {
            serde_json::from_value::<ProjectGrant>(body)
                .unwrap()
                .validate("snow", &request)
        };
        assert!(decode(reply.clone())?.ready);
        for field in [
            "project_id",
            "adapter_id",
            "server",
            "channel",
            "build_id",
            "manifest",
            "runtime",
            "event",
            "generation",
            "adapter_version",
            "schema",
        ] {
            let mut changed = reply.clone();
            changed[field] = if changed[field].is_number() {
                json!(9)
            } else {
                json!("other")
            };
            assert!(decode(changed).is_err(), "{field}");
        }
        Ok(())
    }

    #[test]
    fn reject_invalid_ticket_or_unrelated_heartbeat() -> Result<()> {
        let id = "11".repeat(16);
        let ticket = json!({"id":id, "ticket":"22".repeat(32), "expires":1300, "keys":[]});
        let check = |v| serde_json::from_value::<Launch>(v).unwrap().validate(1000);
        assert!(check(ticket.clone()).is_ok());
        for (field, value) in [
            ("id", json!("ab".repeat(15))),
            ("ticket", json!("!".repeat(64))),
            ("expires", json!(1000)),
            ("expires", json!(1361)),
            ("keys", json!(["unexpected"])),
            ("keys", json!(vec!["ab".repeat(32); 65])),
        ] {
            let mut changed = ticket.clone();
            changed[field] = value;
            assert!(check(changed).is_err(), "{field}");
        }
        let heartbeat =
            json!({"id":id, "project_id":"snow", "ready":true, "admitted":950, "expires":1090});
        let check = |v| {
            serde_json::from_value::<ProjectHeartbeat>(v)
                .unwrap()
                .validate("snow", &id, 1000)
        };
        assert!(check(heartbeat.clone()).is_ok());
        for (field, value) in [
            ("id", json!("22".repeat(16))),
            ("project_id", json!("other")),
            ("ready", json!(false)),
            ("admitted", json!(1065)),
            ("expires", json!(1000)),
            ("expires", json!(1300)),
        ] {
            let mut changed = heartbeat.clone();
            changed[field] = value;
            assert!(check(changed).is_err(), "{field}");
        }
        let pending =
            json!({"id":id, "project_id":"snow", "ready":false, "admitted":0, "expires":1300});
        assert!(!check(pending)?.ready);
        Ok(())
    }

    #[test]
    #[cfg(windows)]
    fn project_grant_routes_keep_the_original_owner() -> Result<()> {
        let root = tempfile::tempdir()?;
        gw_session::seal(
            &root.path().join("launcher.bin"),
            &json!({"scope":"launcher","token":"ab".repeat(32)}),
        )?;
        let api = Api::new(root.path(), "launcher")?;
        let id = "12".repeat(16);
        for action in ["heartbeat", "end"] {
            let legacy = api.session_request(LEGACY_PROJECT, &id, action)?.build()?;
            assert_eq!(legacy.url().path(), format!("/api/v1/client/{action}"));
            let project = api.session_request("snow", &id, action)?.build()?;
            assert_eq!(
                project.url().path(),
                format!("/api/v2/sessions/{id}/{action}")
            );
            assert_eq!(
                serde_json::from_slice::<Value>(project.body().unwrap().as_bytes().unwrap())?,
                json!({"project_id":"snow"})
            );
            assert!(api.session_request("snow", "../bad", action).is_err());
            assert!(api.session_request("../grailwar", &id, action).is_err());
        }
        gw_session::seal(
            &root.path().join("launcher.bin"),
            &json!({"scope":"launcher","provider":"microsoft","token":"ab".repeat(32)}),
        )?;
        let microsoft = Api::new(root.path(), "launcher")?;
        assert!(microsoft.logged_in());
        for project in [LEGACY_PROJECT, "snow"] {
            for action in ["heartbeat", "end"] {
                assert!(microsoft.session_request(project, &id, action).is_err());
            }
        }
        Ok(())
    }
}
