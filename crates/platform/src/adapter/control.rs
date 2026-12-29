use super::*;
use crate::{
    activation::ADDON,
    api::{Api, ProjectDirectory, http_status},
    identity::{Device, random_id},
    install::{
        clean,
        tests::{control_game, seed_objects},
    },
};
use anyhow::Context;
use gwp::{file_hash, safe_join};

// The test runner supplies only a loopback port, disposable Launcher token
// and expected build. No real login, device identifier or Steam write.
#[tokio::test]
#[ignore = "requires a disposable local Web Core, signed objects and a matching Steam installation"]
async fn project_control_set() -> Result<()> {
    const PROJECT: &str = "demo-world";
    ensure!(!game_running()?, "Закройте игру перед проверкой.");
    let objects = PathBuf::from(
        std::env::var_os("GW_TEST_CATALOG_OBJECTS").context("missing local GWP set")?,
    );
    let mut input = std::io::stdin().lines();
    let port = input.next().context("missing local port")??.parse()?;
    let token = input.next().context("missing test session")??;
    let expected = input.next().context("missing Publisher build")??;
    let home = tempfile::tempdir()?;
    let root = home.path();
    let steam = tempfile::tempdir()?;
    let mut api = Api::loopback(root, port, token)?;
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
    seed_objects(&objects, &layout, manifest)?;

    // The second lookup must revalidate the assignment before it may reuse
    // the Runtime and all descriptors. Fail before any external download.
    let update = Update {
        root,
        game: &game,
        api: &api,
        bootstrap: &boot,
        server,
        device: &device,
        graphics: &Default::default(),
        limits: Default::default(),
        full: false,
        notify: Arc::new(|p| assert_ne!(p.phase, "download")),
        cancel: Default::default(),
    };
    let prepared = ctx.prepare(&update, true, None).await?;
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
    assert_eq!(clean(root, &api.trust)?, 0);
    let reopened = api.project_release(PROJECT, server).await?;
    assert_eq!(reopened.runtime_bytes(), first.runtime_bytes());
    assert!(projects::version(root, "grailwar")?.is_none());
    println!(
        "Verified {PROJECT}: 25 native files, 3162 resources, admission, heartbeat, end, restore and clean."
    );
    Ok(())
}
