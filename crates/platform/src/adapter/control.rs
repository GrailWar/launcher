use super::*;
use crate::{
    activation::ADDON,
    api::{Api, ProjectDirectory, http_status},
    download::tests::OBJECT_PORT,
    identity::{Device, random_id},
    install::{clean, tests::control_game},
};
use anyhow::Context;
use gwp::{file_hash, safe_join};
use std::{io::Write, num::NonZeroU16};

// The runner supplies two HTTPS ports, a disposable login and an expected
// build. The original GWP directory is never passed to the client.
#[tokio::test]
#[ignore = "requires a disposable local Web Core, signed objects and a matching Steam installation"]
async fn project_control_set() -> Result<()> {
    const PROJECT: &str = "demo-world";
    ensure!(!game_running()?, "Закройте игру перед проверкой.");
    let ca = PathBuf::from(std::env::var_os("SSL_CERT_FILE").context("missing local CA")?);
    ensure!(ca.is_absolute() && ca.is_file(), "invalid local CA");
    ensure!(std::env::var_os("GW_TEST_CATALOG_OBJECTS").is_none());
    let mut input = std::io::stdin().lines();
    let port: NonZeroU16 = input.next().context("missing local port")??.parse()?;
    let token = input.next().context("missing test session")??;
    let expected = input.next().context("missing Publisher build")??;
    let objects: NonZeroU16 = input.next().context("missing download port")??.parse()?;
    assert_ne!(port, objects);
    ensure!(gwp::is_hash(&token) && gwp::is_hash(&expected));
    let home = tempfile::tempdir()?;
    let root = home.path();
    let steam = tempfile::tempdir()?;
    gw_session::seal(
        &root.join("launcher.bin"),
        &serde_json::json!({"scope":"launcher","token":token}),
    )?;
    let mut api = Api::new(root, "launcher")?;
    api.trust.origin = format!("https://127.0.0.1:{port}");
    let key = |n| {
        hex::encode(
            gwp::SigningKey::from_bytes(&[n; 32])
                .verifying_key()
                .as_bytes(),
        )
    };
    api.trust.manifest_keys = vec![key(9)];
    api.trust.package_keys.push(key(7));
    let player = api.me().await?;
    assert!(!player.account_id.is_empty() && !player.steam.is_empty());
    let directory = api.projects(&ProjectDirectory::default()).await?;
    assert_eq!(api.projects(&directory).await?.projects, directory.projects);
    let card = directory
        .projects
        .iter()
        .find(|p| p.project_id == PROJECT)
        .context("missing project")?;
    assert!(card.capabilities.iter().any(|c| c == "sessions"));
    let ctx = ProjectContext::from_card(card)?;
    let mut boot = api.bootstrap().await?;
    assert!(boot.servers.iter().all(|s| s.id != "control-01"));
    boot.servers = api.project_servers(PROJECT).await?;
    let server = boot.allow("control-01", "27128702")?;
    assert_eq!((server.channel.as_str(), server.generation), ("testing", 1));
    let device = api
        .register(&Device {
            installation: random_id(),
            hardware: String::new(),
            consent: true,
        })
        .await?;
    let first = api.project_release(PROJECT, server).await?;
    assert_eq!(first.id(), expected);
    let manifest = first.manifest();
    assert_eq!(manifest.packages.len(), 8);
    let (game, originals) = control_game(steam.path(), manifest, true)?;
    let layout = projects::profile(root, PROJECT)?;
    assert_eq!(std::fs::read_dir(layout.objects())?.count(), 0);
    let total: u64 = manifest
        .packages
        .iter()
        .map(|p| p.parts[0].asset.size)
        .sum();

    // The second lookup must revalidate the assignment before reusing its
    // metadata. All requests for game objects go to a separate HTTPS site.
    let mut update = Update {
        root,
        game: &game,
        api: &api,
        bootstrap: &boot,
        server,
        device: &device,
        graphics: &Default::default(),
        limits: Default::default(),
        full: false,
        notify: Arc::new(move |p| {
            if p.phase == "download" {
                assert_eq!(p.total, total);
            }
        }),
        cancel: Default::default(),
    };
    let prepared = OBJECT_PORT
        .scope(objects, ctx.prepare(&update, true, None))
        .await?;
    prepared.validate()?;
    let installed = &prepared.installed;
    assert_eq!(installed.build_id(), expected);
    assert_eq!(installed.envelope_id, gwp::digest(first.runtime_bytes()));
    assert_eq!(installed.components.len(), 25);
    let state = projects::state(root, PROJECT)?;
    assert_eq!(state.catalogs.len(), 8);
    assert!(
        state
            .catalogs
            .iter()
            .eq(first.assignment.catalog_refs.iter().map(|r| &r.catalog_id))
    );
    assert_eq!(state.files.len(), 3162);
    for (name, hash) in &state.files {
        assert_eq!(
            &file_hash(safe_join(&game.directory.join(ADDON), name, false)?)?,
            hash
        );
    }
    for (name, hash) in &installed.components {
        assert_eq!(&file_hash(safe_join(&game.directory, name, false)?)?, hash);
    }
    let wrong_build = api.begin(server, &device, installed, "42").await;
    assert_eq!(wrong_build.as_ref().err().and_then(http_status), Some(409));
    let grant = api.begin(server, &device, installed, &game.build).await?;
    let hb = api.project_heartbeat(PROJECT, &grant.id).await?;
    assert!(hb.ready && hb.admitted > 0);
    api.end_project(PROJECT, &grant.id).await?;
    let closed = api.project_heartbeat(PROJECT, &grant.id).await;
    assert_eq!(closed.as_ref().err().and_then(http_status), Some(404));
    prepared
        .running()
        .context("missing installation lease")?
        .finish(&api.trust)?;
    assert_eq!(originals.len(), 7);
    for name in installed.components.keys() {
        let file = game.directory.join(name);
        if let Some(hash) = originals.get(name) {
            assert_eq!(&file_hash(file)?, hash);
        } else {
            assert!(!file.try_exists()?);
        }
    }
    assert!(!game.directory.join(ADDON).try_exists()? && !needs_recovery(root));
    drop(prepared);

    // Damage one byte in the temporary cache without changing file length.
    // The repair must fetch only this one package and leave Steam untouched.
    let runtime = &manifest
        .packages
        .iter()
        .find(|p| p.id == "grailwar-runtime")
        .context("missing runtime")?
        .parts[0]
        .asset;
    let path = safe_join(&layout.objects(), &format!("{}.gwp", runtime.sha256), false)?;
    {
        let mut file = std::fs::OpenOptions::new().write(true).open(&path)?;
        crate::download::require_single_link(&file)?;
        assert_eq!(file.metadata()?.len(), runtime.size);
        file.write_all(&[0])?;
    }
    assert_ne!(file_hash(&path)?, runtime.sha256);
    let repair = runtime.size;
    update.notify = Arc::new(move |p| {
        if p.phase == "download" {
            assert_eq!(p.total, repair);
        }
    });
    let fixed = OBJECT_PORT
        .scope(objects, ctx.prepare(&update, false, None))
        .await?;
    assert_eq!(fixed.installed.build_id(), expected);
    assert_eq!(file_hash(&path)?, runtime.sha256);
    drop(fixed);
    assert_eq!(clean(root, &api.trust)?, 0);
    update.notify = Arc::new(|p| assert_ne!(p.phase, "download"));
    let reopened = OBJECT_PORT
        .scope(objects, ctx.prepare(&update, false, None))
        .await?;
    assert_eq!(reopened.installed.build_id(), expected);
    assert_eq!(reopened.envelope_id(), gwp::digest(first.runtime_bytes()));
    assert!(!game.directory.join(ADDON).try_exists()? && !needs_recovery(root));
    assert!(projects::version(root, "grailwar")?.is_none());
    println!(
        "Verified {PROJECT}: 25 native files, 3162 resources, admission, heartbeat, end, restore, {repair} repair bytes and warm cache."
    );
    Ok(())
}
