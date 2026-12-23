use anyhow::{Result, ensure};
use gw_platform::api::{Api, allowed_page};
use tauri_plugin_updater::{Update, UpdaterExt};

pub async fn check(
    app: &tauri::AppHandle,
    api: &Api,
    endpoint: &str,
    component: &str,
) -> Result<Option<Update>> {
    let mut address = allowed_page(&api.trust.origin, endpoint)?;
    if let Some(channel @ ("development" | "staging")) = option_env!("GW_UPDATE_CHANNEL") {
        address.query_pairs_mut().append_pair("channel", channel);
    }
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
        "/releases/download/gw-{}-v{}/GrailWar-{}-{}-x64-setup.exe",
        component.to_ascii_lowercase(),
        update.version,
        component,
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
            && url.path().ends_with(&suffix)
            && !update.signature.is_empty(),
        "Некорректный источник обновления."
    );
    Ok(Some(update))
}
pub fn install(update: Update, bytes: Vec<u8>) -> Result<()> {
    if let Some(value) = update.raw_json.get("sha256") {
        ensure!(
            value.as_str() == Some(gwp::digest(&bytes).as_str()),
            "SHA-256 установщика не совпал."
        );
    }
    update.install(bytes)?;
    Ok(())
}
