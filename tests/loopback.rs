// Compiled only by the two Rust test binaries. Ephemeral TLS root and socket belong
// to the Go test harness. No DNS, proxy, global CA installation or production keys.
pub(crate) fn fixture() -> std::path::PathBuf {
    std::env::var_os("GW_JOURNEY_DIR")
        .expect("run TestClientJourney via the Go test harness")
        .into()
}
pub(crate) fn trust() -> gw_session::Trust {
    let dir = fixture();
    let key = std::fs::read_to_string(dir.join("public")).unwrap();
    gw_session::Trust {
        origin: "https://grailwar.test".into(),
        manifest_keys: vec![key],
        updater_key: String::new(),
        mirrors: vec![],
    }
}
macro_rules! loopback_tls {
    ($client:expr) => {{
        if ::std::env::var_os("GW_JOURNEY_DIR").is_some() {
            let dir = $crate::loopback::fixture();
            let addr: ::std::net::SocketAddr =
                ::std::fs::read_to_string(dir.join("address"))?.parse()?;
            anyhow::ensure!(addr.ip().is_loopback(), "external journey server");
            let root = reqwest::Certificate::from_der(&::std::fs::read(dir.join("root.der"))?)?;
            let mut http = $client
                .no_proxy()
                .tls_built_in_root_certs(false)
                .add_root_certificate(root);
            for name in [
                "grailwar.test",
                "api.github.com",
                "uploads.github.com",
                "github.com",
            ] {
                http = http.resolve(name, addr);
            }
            http
        } else {
            $client
        }
    }};
}
pub(crate) use loopback_tls;
