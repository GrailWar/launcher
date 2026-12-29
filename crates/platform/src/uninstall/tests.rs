use super::*;
use crate::{activation::Active, graphics::Selected};
use gwp::{
    Asset, Builder, Component, ComponentFile, Envelope, Manifest, Options, SigningKey, digest,
    scan_assets,
};
use std::collections::BTreeMap;

#[test]
fn addon_cleanup_stops_if_steam_starts_gmod_and_can_resume() -> Result<()> {
    let home = tempfile::tempdir()?;
    let addon = home.path().join("addon");
    fs::create_dir_all(addon.join("maps"))?;
    let mut files = BTreeMap::new();
    for name in ["maps/a.bsp", "maps/b.bsp"] {
        fs::write(addon.join(name), name)?;
        files.insert(name.to_owned(), digest(name));
    }
    let mut checks = 0;
    let result = clean_addon(&addon, &files, || {
        checks += 1;
        Ok(checks == 2)
    });
    assert!(result.is_err());
    assert_eq!(fs::read_dir(addon.join("maps"))?.count(), 1);
    clean_addon(&addon, &files, || Ok(false))?;
    assert!(!addon.exists());
    Ok(())
}

#[test]
fn app_lock_and_scoped_purge() -> Result<()> {
    let home = tempfile::tempdir()?;
    let root = home.path();
    let guard = app_guard(root)?;
    assert!(app_guard(root).is_err());
    drop(guard);
    drop(app_guard(root)?);
    let id = random_id();
    let folder = root.join("builds").join(&id);
    fs::create_dir_all(&folder)?;
    fs::write(folder.join("user.png"), b"untouched")?;
    let assets = root.join("objects");
    fs::create_dir(&assets)?;
    let object = assets.join(format!("{id}.bin.partial"));
    fs::write(&object, b"partial")?;
    fs::write(assets.join("notes.txt"), b"user")?;
    let project = root.join("projects/amber");
    let save = project.join("installations/default/user/saves/world/level.dat");
    fs::create_dir_all(save.parent().unwrap())?;
    fs::write(&save, b"player-owned")?;
    let artwork = root.join("artwork").join(format!("{id}.webp"));
    fs::create_dir_all(artwork.parent().unwrap())?;
    fs::write(&artwork, b"cached")?;
    for path in ["settings.json", "join-times.json"] {
        fs::write(project.join(path), b"{}")?;
    }
    clear_cache(root)?;
    assert!(!object.exists() && !artwork.exists());
    assert!(!project.join("settings.json").exists() && !project.join("join-times.json").exists());
    assert_eq!(fs::read(&save)?, b"player-owned");
    assert!(assets.join("notes.txt").is_file() && folder.join("user.png").is_file());
    Ok(())
}

#[test]
fn uninstall_requires_signature_restores_stock_and_preserves_user_files() -> Result<()> {
    let home = tempfile::tempdir()?;
    let game = tempfile::tempdir()?;
    let input = tempfile::tempdir()?;
    let layout = Layout::new(game.path(), home.path())?;
    let signer = SigningKey::from_bytes(&[18; 32]);
    let mut trust = Trust {
        origin: "https://grailwar.ru".into(),
        manifest_keys: vec![],
        package_keys: vec![],
        mirrors: vec![],
        updater_key: String::new(),
    };
    fs::create_dir(input.path().join("materials"))?;
    let mut files = BTreeMap::new();
    for name in ["materials/original.png", "materials/edited.png"] {
        fs::write(input.path().join(name), b"logo")?;
        files.insert(name.into(), digest("logo"));
    }
    let package = Builder {
        options: &Options::default(),
        directory: &layout.objects(),
        signer: &signer,
        secret: None,
        progress: &|_, _, _| Ok(()),
    }
    .build(&scan_assets(input.path(), &[])?.sources, None)?;
    let mut components = Selected::new();
    let mut sets = vec![];
    let stock = "bin/win64/icudtl.dat";
    let dll = "garrysmod/lua/bin/gmcl_grailwar_win64.dll";
    for (name, kind, content, original) in [
        (stock, "cef", "changed", Some(digest("stock"))),
        (dll, "runtime", "runtime", None),
    ] {
        let f = ComponentFile {
            target: name.into(),
            asset: Asset {
                size: content.len() as u64,
                sha256: digest(content),
                urls: vec![],
            },
            original,
        };
        components.insert(name.into(), f.clone());
        sets.push(Component {
            kind: kind.into(),
            version: "0.1.0".into(),
            builds: vec!["12345".into()],
            files: vec![f],
        });
        fs::write(safe_join(&layout.game, name, true)?, content)?;
    }
    let manifest = Manifest {
        schema: 1,
        channel: "testing".into(),
        generation: 1,
        runtime: "0.1.0".into(),
        min_launcher: "0.1.0".into(),
        packages: vec![package],
        components: sets,
    };
    let raw = serde_json::to_vec(&Envelope::sign(&manifest, &signer)?)?;
    let hash = digest(&raw);
    fs::write(
        layout.root.join("releases").join(format!("{hash}.json")),
        raw,
    )?;
    let active = Active {
        files,
        components,
        modules: BTreeMap::new(),
        catalogs: vec![],
        manifest: hash,
        channel: "testing".into(),
        generation: 1,
        transaction: random_id(),
    };
    fs::write(
        layout.base.join("active.json"),
        serde_json::to_vec(&active)?,
    )?;
    fs::create_dir_all(layout.addon().join("materials"))?;
    fs::write(layout.addon().join("materials/original.png"), b"logo")?;
    fs::write(layout.addon().join("materials/edited.png"), b"custom")?;
    fs::write(layout.addon().join("notes.txt"), b"user")?;
    let third_party = layout.game.join("garrysmod/addons/other.gma");
    fs::write(&third_party, b"other")?;
    let backup = layout.base.join("stock").join(digest("stock"));
    fs::write(&backup, b"stock")?;
    assert!(detach(&layout, &trust).is_err());
    trust
        .manifest_keys
        .push(hex::encode(signer.verifying_key().as_bytes()));
    fs::write(&backup, b"corrupt")?;
    assert!(detach(&layout, &trust).is_err());
    assert!(layout.game.join(dll).exists());
    assert_eq!(fs::read(layout.game.join(stock))?, b"changed");
    fs::write(&backup, b"stock")?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Force a real sharing violation after the binary swap but before
        // cleanup. Recovery must still know which stock copy it can remove.
        let locked = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(layout.addon().join("materials/original.png"))?;
        assert!(detach(&layout, &trust).is_err());
        assert!(!layout.game.join(dll).exists());
        assert_eq!(fs::read(layout.game.join(stock))?, b"stock");
        assert_eq!(layout.current()?.components, active.components);
        assert!(backup.exists());
        drop(locked);
    }
    detach(&layout, &trust)?;
    assert!(!layout.game.join(dll).exists());
    assert_eq!(fs::read(layout.game.join(stock))?, b"stock");
    assert_eq!(fs::read(third_party)?, b"other");
    assert!(!layout.addon().join("materials/original.png").exists());
    assert_eq!(
        fs::read(layout.addon().join("materials/edited.png"))?,
        b"custom"
    );
    assert_eq!(fs::read(layout.addon().join("notes.txt"))?, b"user");
    assert!(!layout.base.exists());
    assert!(layout.objects().exists());
    detach(&layout, &trust)?;
    Ok(())
}

#[cfg(windows)]
#[test]
fn moving_steam_preserves_ownership_and_a_replaced_copy_is_ignored() -> Result<()> {
    let home = tempfile::tempdir()?;
    let other = tempfile::tempdir()?;
    let libs = tempfile::tempdir()?;
    let game = libs.path().join("GarrysMod");
    fs::create_dir(&game)?;
    let first = tracked_layout(home.path(), &game)?;
    let id = owner(&first.base)?.unwrap();
    assert!(tracked_layout(other.path(), &game).is_err());
    let moved = libs.path().join("moved/GarrysMod");
    fs::create_dir(moved.parent().unwrap())?;
    fs::rename(&game, &moved)?;
    let trust = Trust::load()?;
    assert!(remove_game_files(home.path(), &trust).is_err());
    assert!(home.path().join(RECEIPT).is_file());
    let moved_layout = tracked_layout(home.path(), &moved)?;
    assert_eq!(owner(&moved_layout.base)?, Some(id));
    fs::create_dir(&game)?;
    let foreign = tracked_layout(other.path(), &game)?;
    let foreign_id = owner(&foreign.base)?;
    remove_game_files(home.path(), &trust)?;
    assert!(!moved_layout.base.exists());
    assert_eq!(owner(&foreign.base)?, foreign_id);
    assert!(!home.path().join(RECEIPT).exists());
    assert!(other.path().join(RECEIPT).is_file());
    Ok(())
}
