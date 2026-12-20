use super::runtime;
use crate::{identity::random_id, play::GameSession};
use anyhow::{Context, Result, ensure};
use gw_presence::{State, View};
use serde_json::{Value, json};
use std::ffi::{CStr, CString};
use tokio::sync::{oneshot, watch};

async fn bridge(action: &str, body: Value) -> Result<Value> {
    use ring::hmac;
    let builder = reqwest::Client::builder();
    let http = crate::loopback::loopback_tls!(builder).build()?;
    let key = std::env::var("GW_JOURNEY_BRIDGE")?;
    let stamp = gw_session::now();
    let nonce = &random_id()[..32];
    let path = format!("/api/v1/bridge/{action}");
    let body = serde_json::to_vec(&body)?;
    let canonical = format!(
        "POST\n{path}\ntest\n{stamp}\n{nonce}\n{}",
        gwp::digest(&body)
    );
    let signature = hmac::sign(
        &hmac::Key::new(hmac::HMAC_SHA256, key.as_bytes()),
        canonical.as_bytes(),
    );
    Ok(http
        .post(format!("https://grailwar.test{path}"))
        .header("X-GW-Server", "test")
        .header("X-GW-Nonce", nonce)
        .header("X-GW-Time", stamp)
        .header("X-GW-Signature", hex::encode(signature.as_ref()))
        .body(body)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
}

// Exercise the launcher's ordinary session loop. Only the creation of a Steam process
// is substituted. Runtime uses its actual DPAPI ticket, native pipe, VFS and C ABI.
pub(super) async fn handoff(s: &GameSession<'_>, mut view: watch::Receiver<View>) -> Result<()> {
    let (tx, rx) = oneshot::channel();
    let launcher = s.run_with(|_, addr| {
        ensure!(addr.to_string() == "127.0.0.1:27015");
        tx.send(addr).map_err(|_| anyhow::anyhow!("no peer"))?;
        Ok(())
    });
    let runtime = async {
        view.wait_for(|v| v.state == State::Connecting).await?;
        let provision = bridge("poll", json!({"Mode":"LOBBY","Online":3,"Capacity":128})).await?;
        ensure!(provision["ClientRequired"] == true);
        let gate = &provision["Admissions"][0];
        let address = rx.await?.to_string();
        ensure!(runtime::start_in("127.0.0.1:1", s.root, &s.api.trust).is_err());
        runtime::start_in(&address, s.root, &s.api.trust)?;
        ensure!(!runtime::gw_runtime_world());
        let first = runtime::gw_runtime_path(0);
        ensure!(!first.is_null());
        let file = unsafe { CStr::from_ptr(first) }.to_str()?;
        ensure!(file.ends_with(".lua"));
        let target = CString::new("grailwar/gamemode/core/loader.lua")?;
        let size = unsafe { runtime::gw_runtime_script(target.as_ptr(), std::ptr::null_mut(), 0) };
        ensure!(size > 0);
        let mut bytes = vec![0u8; size as usize];
        ensure!(
            unsafe { runtime::gw_runtime_script(target.as_ptr(), bytes.as_mut_ptr(), bytes.len()) }
                == size
        );
        ensure!(
            bytes
                == std::fs::read(
                    crate::loopback::fixture().join("server/gamemode/core/loader.lua")
                )?
        );
        let mut proof = [0u8; 512];
        ensure!(unsafe { runtime::gw_runtime_proof(proof.as_mut_ptr(), proof.len()) });
        ensure!(!unsafe { runtime::gw_runtime_proof(proof.as_mut_ptr(), proof.len()) });
        let mut body: Value =
            serde_json::from_slice(CStr::from_bytes_until_nul(&proof)?.to_bytes())?;
        ensure!(
            body["Generation"] == gate["Generation"]
                && body["Runtime"] == gate["Runtime"]
                && body["ID"] == gate["ID"]
        );
        body["Steam"] = gate["Steam"].clone();
        let admitted = bridge("admit", body.clone()).await?;
        ensure!(bridge("admit", body).await.is_err());
        let start = admitted["admitted"].as_u64().context("missing admission")?;
        ensure!(view.borrow().state == State::Connecting);
        ensure!(runtime::gw_runtime_world());
        view.wait_for(|v| v.state == State::Playing { started: start })
            .await?;
        ensure!(view.borrow().online.and_then(|v| v.numbers()) == Some((3, 128)));
        ensure!(!s.root.join(gw_session::TICKET).exists());
        runtime::gw_runtime_end();
        view.wait_for(|v| v.state == State::Launcher).await?;
        Ok::<(), anyhow::Error>(())
    };
    tokio::try_join!(launcher, runtime)?;
    let after = bridge("poll", json!({"Mode":"LOBBY","Online":3,"Capacity":128})).await?;
    ensure!(after["Admissions"].is_null());
    Ok(())
}
