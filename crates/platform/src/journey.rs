#[cfg(windows)]
#[path = "journey_game.rs"]
mod game_test;
#[cfg(windows)]
#[path = "../../../native/client-runtime/rust/src/lib.rs"]
mod runtime;
use crate::{
    activation::Layout,
    api::Api,
    graphics::Graphics,
    identity::{Device, random_id},
    install::Update,
    loopback,
    steam::Game,
};
use anyhow::{Context, Result, ensure};
#[cfg(windows)]
use game_test::handoff;
use std::{fs, path::PathBuf, sync::Arc};
use tokio_util::sync::CancellationToken;

#[tokio::test]
#[ignore = "run through Go TestClientJourney with private TLS and MariaDB"]
async fn client_journey() -> Result<()> {
    let dir = loopback::fixture();
    let op = std::env::var("GW_JOURNEY_OPERATION")?;
    let root = PathBuf::from(std::env::var_os("GW_JOURNEY_ROOT").unwrap());
    let client = dir.join("client");
    let game = Game {
        steam: dir.join("steam"),
        directory: dir.join("game"),
        build: "12345".into(),
        branch: "test".into(),
    };
    fs::create_dir_all(&client)?;
    fs::create_dir_all(&game.directory)?;
    gw_session::seal(
        &client.join("launcher.bin"),
        &std::env::var("GW_JOURNEY_PLAYER")?,
    )?;
    let mut api = Api::new(&client, "launcher")?;
    api.trust = loopback::trust();
    ensure!(api.me().await?.staff);
    let b = api.bootstrap().await?;
    ensure!(b.protocol == 1 && b.discord.large_image == "grailwar");
    let s = b.allow("test", &game.build)?;
    ensure!(s.online().is_some() && s.players == Some(3) && s.capacity == Some(128));
    let device = Device {
        installation: gwp::digest("fixture installation"),
        hardware: gwp::digest("fixture device"),
        consent: true,
    };
    let id = api.register(&device).await?;
    let layout = Layout::new(&game.directory, &client)?;
    let graphics = Graphics::default();
    let update = Update {
        root: &client,
        game: &game,
        api: &api,
        bootstrap: &b,
        server: s,
        device: &id,
        graphics: &graphics,
        full: true,
        notify: Arc::new(|_| {}),
        cancel: CancellationToken::new(),
        limits: Default::default(),
    };
    let installed = update.execute().await?;
    let m = &installed.manifest;
    ensure!(
        m.generation
            == match op.as_str() {
                "install" => 2,
                "incremental" => 3,
                "restored" => 4,
                _ => 0,
            }
    );
    let target = layout.addon().join("materials/grailwar.png");
    let original = root.join("../launcher/assets/client/logo.png");
    ensure!(gwp::file_hash(&target)? == gwp::file_hash(&original)?);
    let runtime = game
        .directory
        .join("garrysmod/lua/bin/gmcl_grailwar_win64.dll");
    ensure!(
        gwp::file_hash(&runtime)?
            == gwp::file_hash(root.join("out/native/release/gmcl_grailwar_win64.dll"))?
    );
    ensure!(
        walkdir::WalkDir::new(&game.directory)
            .into_iter()
            .all(|e| e.is_ok_and(|f| !f.path().to_string_lossy().ends_with(".lua")))
    );
    if op == "install" {
        std::fs::write(&target, b"broken")?;
        let part = &m.packages[0].parts[0].asset;
        let object = layout.objects().join(format!("{}.gwp", part.sha256));
        std::fs::write(&object, b"corrupt")?;
        update.execute().await?;
        ensure!(
            gwp::file_hash(&object)? == part.sha256
                && gwp::file_hash(&target)? == gwp::file_hash(original)?
        );
        update.execute().await?;
    }
    ensure!(
        s.generation == m.generation,
        "stale announced release {} at install {}",
        s.generation,
        m.generation
    );
    let mut fast = update;
    fast.full = false;
    let before = layout.current()?.transaction;
    let start = std::time::Instant::now();
    ensure!(fast.execute().await?.envelope_id == installed.envelope_id);
    println!("signed cached preflight {:?}", start.elapsed());
    #[cfg(windows)]
    crate::standby::exercise(&fast,&installed).await?;
    ensure!(
        layout.current()?.transaction == before,
        "cached launch should not rewrite the installation"
    );
    if op == "install" {
        std::fs::write(&runtime, b"damaged")?;
        fast.execute().await?;
        ensure!(
            gwp::file_hash(&runtime)?
                == gwp::file_hash(root.join("out/native/release/gmcl_grailwar_win64.dll"))?
        );
        ensure!(layout.current()?.transaction != before);
    }
    let started = api
        .begin(
            s,
            &id,
            m,
            &installed.envelope,
            &game.build,
            &installed.components,
        )
        .await?;
    let mut keys = gwp::Keys {
        signing: api.trust.keys()?,
        ..Default::default()
    };
    for k in started.keys.context("no decryption key")? {
        keys.add_secret(gwp::Secret::new(gwp::key32(&k)?));
    }
    let v = gwp::Vfs::mount(&layout.objects(), m, &keys, 8)?;
    let name = "grailwar/gamemode/core/loader.lua";
    let mut actual = vec![];
    v.copy_to(name, &mut actual)?;
    let src = if op == "incremental" {
        dir.join("server")
    } else {
        root.join("GrailWar-main")
    };
    ensure!(actual == fs::read(src.join("gamemode/core/loader.lua"))?);
    ensure!(!api.heartbeat(&started.id).await?.ready);
    api.end(&started.id).await?;
    ensure!(api.heartbeat(&started.id).await.is_err());
    let mut wrong = installed.components.clone();
    wrong.insert(
        "garrysmod/lua/bin/gmcl_grailwar_win64.dll".into(),
        random_id(),
    );
    ensure!(
        api.begin(s, &id, m, &installed.envelope, &game.build, &wrong)
            .await
            .is_err()
    );
    #[cfg(windows)]
    if op == "install" {
        use gw_presence::View;
        let (presence, rx) = tokio::sync::watch::channel(View {
            enabled: true,
            config: b.discord.clone(),
            online: s.online(),
            ..View::default()
        });
        let session = crate::play::GameSession {
            api: &api,
            game: &game,
            server: s,
            installed: &installed,
            root: &client,
            device: &id,
            cache_mib: 8,
            presence,
            world_ready: None,
            cancel: CancellationToken::new(),
        };
        tokio::time::timeout(std::time::Duration::from_secs(30), handoff(&session, rx)).await??;
    }
    Ok(())
}
