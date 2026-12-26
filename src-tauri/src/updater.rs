use anyhow::{Result, ensure};
use gw_platform::api::{Api, allowed_page};
use tauri_plugin_updater::{Update, UpdaterExt};

pub async fn check(app: &tauri::AppHandle, api: &Api, endpoint: &str) -> Result<Option<Update>> {
    let address = allowed_page(&api.trust.origin, endpoint)?;
    ensure!(
        address.path() == "/api/v1/client/launcher" && address.query().is_none(),
        "Неверный адрес обновления."
    );
    let updater = app
        .updater_builder()
        .endpoints(vec![address])?
        .pubkey(&api.trust.updater_key)
        .timeout(std::time::Duration::from_secs(90))
        .build()?;
    let Some(update) = updater.check().await? else {
        return Ok(None);
    };
    let url = &update.download_url;
    let suffix = format!(
        "/releases/download/gw-launcher-v{0}/GrailWar-Launcher-{0}-x64-setup.exe",
        update.version
    );
    ensure!(
        url.scheme() == "https"
            && url.host_str() == Some("github.com")
            && url.port().is_none()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.path() == format!("/GrailWar/launcher{suffix}")
            && !update.signature.is_empty()
            && update.raw_json["sha256"].as_str().is_some_and(gwp::is_hash),
        "Некорректный источник обновления."
    );
    Ok(Some(update))
}
pub fn install(update: Update, bytes: Vec<u8>) -> Result<()> {
    ensure!(
        update.raw_json["sha256"].as_str() == Some(gwp::digest(&bytes).as_str()),
        "SHA-256 установщика не совпал."
    );
    update.install(bytes)?;
    Ok(())
}
