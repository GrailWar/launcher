use super::*;
use gwp::{Builder, Options, SigningKey, scan_assets};
use std::sync::Arc;

fn pe(dll: bool) -> [u8; 512] {
    let mut image = [0u8; 512];
    image[..2].copy_from_slice(b"MZ");
    image[60] = 64;
    image[64..71].copy_from_slice(b"PE\0\0\x64\x86\x01");
    image[84] = 240;
    image[86] = 2;
    image[87] = if dll { 0x20 } else { 0 };
    image[88..90].copy_from_slice(&[0x0b, 2]);
    image
}

fn record(steam: &Path, build: &str, state: u32) -> Result<()> {
    fs::write(
        steam.join("steamapps/appmanifest_4000.acf"),
        format!(
            "\"appid\" \"4000\"\n\"installdir\" \"GarrysMod\"\n\"StateFlags\" \"{state}\"\n\"buildid\" \"{build}\""
        ),
    )?;
    Ok(())
}

fn steam_fixture(steam: &Path) -> Result<Game> {
    let dir = steam.join("steamapps/common/GarrysMod");
    fs::create_dir_all(dir.join("garrysmod"))?;
    fs::create_dir_all(dir.join("bin/win64"))?;
    fs::write(steam.join("steam.exe"), [])?;
    for name in [
        "gmod_win64.exe",
        "bin/win64/engine.dll",
        "bin/win64/shaderapidx9.dll",
    ] {
        let file = dir.join(name);
        fs::write(&file, pe(name.ends_with(".dll")))?;
        assert!(!crate::steam::pe64(&file, name.ends_with(".exe"))?);
    }
    record(steam, "42", 4)?;
    crate::steam::discover(Some(steam))
}

#[test]
fn install_repair_remove_and_block_unexpected() -> Result<()> {
    let home = tempfile::tempdir()?;
    let game = tempfile::tempdir()?;
    let inputs = tempfile::tempdir()?;
    let layout = Layout::new(game.path(), home.path())?;
    let key = SigningKey::from_bytes(&[42; 32]);
    let mats = inputs.path().join("materials");
    fs::create_dir(&mats)?;
    fs::write(mats.join("a.png"), b"012345")?;
    fs::write(mats.join("b.png"), b"kept")?;
    let run = |version, full| -> Result<()> {
        let o = Options {
            version,
            ..Options::default()
        };
        let files = scan_assets(inputs.path(), &[])?.sources;
        let pkg = Builder {
            options: &o,
            directory: &layout.objects(),
            signer: &key,
            secret: None,
            progress: &|_, _, _| Ok(()),
        }
        .build(&files, None)?;
        let m = Manifest {
            generation: version,
            channel: "production".into(),
            runtime: "0.1.0".into(),
            min_launcher: "0.1.0".into(),
            schema: 1,
            packages: vec![pkg],
            components: vec![],
        };
        let raw = serde_json::to_vec(&Envelope::sign(&m, &key)?)?;
        let old = layout.current()?;
        layout.check_unknown(&old)?;
        let reused = layout.addon().join("materials/b.png");
        Activation {
            layout: layout.clone(),
            old,
            manifest: m,
            catalogs: vec![],
            keys: Keys {
                signing: vec![key.verifying_key()],
                ..Keys::default()
            },
            full,
            components: Selected::new(),
            notify: Arc::new(move |step| {
                if version == 2 && step.phase == "install" && step.done == 0 {
                    // This file passed inspection, then changed before linking.
                    replace_preserving_stamp(&reused, b"oops").unwrap();
                }
            }),
            cancel: CancellationToken::new(),
        }
        .apply(&digest(&raw), &raw)?;
        Ok(())
    };
    run(1, false)?;
    let target = layout.addon().join("materials/a.png");
    assert_eq!(fs::read(&target)?, b"012345");
    fs::write(&target, b"broken")?;
    run(1, true)?;
    assert_eq!(fs::read(&target)?, b"012345");
    fs::remove_file(mats.join("a.png"))?;
    run(2, false)?;
    assert!(!target.exists());
    assert_eq!(fs::read(layout.addon().join("materials/b.png"))?, b"kept");
    let extra = layout.addon().join("unexpected.dll");
    fs::write(&extra, b"user")?;
    assert!(run(3, true).is_err());
    assert_eq!(fs::read(&extra)?, b"user");
    assert_eq!(Metadata::open(home.path())?.floor("production")?, 2);
    Ok(())
}

#[test]
fn aborted_staging_removes_only_the_new_transaction() -> Result<()> {
    let home = tempfile::tempdir()?;
    let game = tempfile::tempdir()?;
    let layout = Layout::new(game.path(), home.path())?;
    let id = random_id();
    let (tx, stage) = layout.stage(&id)?;
    assert_eq!(
        stage.canonicalize()?,
        layout
            .base
            .join("transactions")
            .join(&id)
            .join("addon")
            .canonicalize()?
    );
    let marker = stage.join("map.bsp");
    fs::write(&marker, b"partial")?;
    assert!(layout.stage(&id).is_err());
    assert_eq!(fs::read(&marker)?, b"partial");
    let previous = layout.base.join("transactions").join(random_id());
    fs::create_dir(&previous)?;
    fs::write(previous.join("old-0"), b"keep")?;
    drop(tx);
    assert!(!stage.exists());
    assert_eq!(fs::read(previous.join("old-0"))?, b"keep");
    Ok(())
}

#[test]
fn cancelled_or_outdated_preparation_leaves_no_stock_or_journal() -> Result<()> {
    let home = tempfile::tempdir()?;
    let steam = tempfile::tempdir()?;
    let game = steam_fixture(steam.path())?;
    let layout = Layout::new(&game.directory, home.path())?;
    let mut next = Active {
        transaction: random_id(),
        generation: 1,
        channel: "production".into(),
        manifest: digest("release"),
        ..Default::default()
    };
    let hash = digest("module");
    fs::write(layout.objects().join(format!("{hash}.bin")), b"module")?;
    for path in ["bin/win64/one.dat", "bin/win64/two.dat"] {
        fs::write(game.directory.join(path), b"stock")?;
        next.components.insert(
            path.into(),
            gwp::ComponentFile {
                target: path.into(),
                original: Some(digest("stock")),
                asset: Asset {
                    size: 6,
                    sha256: hash.clone(),
                    urls: vec![],
                },
            },
        );
    }
    for cancel in [true, false] {
        let token = CancellationToken::new();
        let (tx, dir) = layout.stage(&next.transaction)?;
        fs::write(dir.join("test"), b"staged")?;
        if cancel {
            token.cancel();
        } else {
            // The final Steam check runs after preparing both replacements.
            record(steam.path(), "43", 4)?;
        }
        let err = layout
            .commit(&Active::default(), &next, Some(tx), &token, Some(&game))
            .unwrap_err();
        let expected = if cancel {
            "отменена"
        } else {
            "изменилась"
        };
        assert!(err.to_string().contains(expected), "{err}");
        for path in next.components.keys() {
            assert_eq!(fs::read(game.directory.join(path))?, b"stock");
        }
        assert!(!layout.addon().exists());
        assert!(!layout.base.join("pending.json").exists());
        assert!(!layout.base.join("active.json").exists());
        for subdir in ["transactions", "stock"] {
            assert_eq!(fs::read_dir(layout.base.join(subdir))?.count(), 0);
        }
    }
    Ok(())
}

#[test]
fn recover_interrupted_directory_swap() -> Result<()> {
    let home = tempfile::tempdir()?;
    let game = tempfile::tempdir()?;
    let layout = Layout::new(game.path(), home.path())?;
    let id = random_id();
    let d = layout.base.join("transactions").join(&id);
    fs::create_dir_all(d.join("old-addon"))?;
    fs::write(d.join("old-addon/keep"), b"ok")?;
    fs::create_dir_all(layout.addon())?;
    fs::write(layout.addon().join("new"), b"no")?;
    let intent = serde_json::json!({"id":id,"addon":true,"old_addon":true,"ops":[]});
    fs::write(
        layout.base.join("pending.json"),
        serde_json::to_vec(&intent)?,
    )?;
    layout.recover()?;
    layout.recover()?;
    assert_eq!(fs::read(layout.addon().join("keep"))?, b"ok");
    assert!(!layout.addon().join("new").exists());
    Ok(())
}

#[test]
fn recovery_rejects_an_unrecognized_browser_executable() -> Result<()> {
    let home = tempfile::tempdir()?;
    let game = tempfile::tempdir()?;
    let layout = Layout::new(game.path(), home.path())?;
    let id = random_id();
    let dir = layout.base.join("transactions").join(&id);
    fs::create_dir_all(&dir)?;
    let pending = layout.base.join("pending.json");
    let backup = dir.join("old-0");
    fs::write(&backup, b"foreign")?;
    let target = safe_join(&layout.game, gwp::CEF_BOOTSTRAP, true)?;
    for (was, new) in [
        (Some(digest(b"foreign")), None),
        (None, Some(digest(b"foreign"))),
    ] {
        let intent = serde_json::json!({"id":id,"addon":false,"old_addon":false,
            "ops":[{"target":gwp::CEF_BOOTSTRAP,"was":was,"new":new}]});
        fs::write(&pending, serde_json::to_vec(&intent)?)?;
        assert!(layout.recover().is_err());
        assert!(!target.try_exists()? && pending.try_exists()?);
        assert_eq!(fs::read(&backup)?, b"foreign");
    }
    Ok(())
}

#[test]
fn rollback_preflights_every_backup_and_can_resume_after_each_rename() -> Result<()> {
    let home = tempfile::tempdir()?;
    let game = tempfile::tempdir()?;
    let layout = Layout::new(game.path(), home.path())?;
    let first = "bin/win64/first.dat";
    let second = "bin/win64/second.dat";
    let a = safe_join(&layout.game, first, true)?;
    let b = safe_join(&layout.game, second, true)?;
    let pending = layout.base.join("pending.json");
    let stock = layout.base.join("stock").join(digest("stock"));
    let id = random_id();
    let dir = layout.base.join("transactions").join(&id);
    fs::create_dir(&dir)?;
    let intent = serde_json::json!({"id":id,"addon":false,"old_addon":false,"ops":[
        {"target":first,"was":digest("stock"),"new":digest("changed")},
        {"target":second,"was":null,"new":digest("inserted")}
    ]});
    let journal = serde_json::to_vec(&intent)?;
    fs::write(&pending, &journal)?;
    fs::write(&a, b"changed")?;
    fs::write(&b, b"inserted")?;
    for damage in ["missing", "stock", "transaction", "unexpected"] {
        match damage {
            "stock" => fs::write(&stock, b"damaged")?,
            "transaction" => fs::write(dir.join("old-0"), b"damaged")?,
            "unexpected" => {
                fs::write(dir.join("old-0"), b"stock")?;
                fs::write(&a, b"user")?;
            }
            _ => {}
        }
        assert!(layout.recover().is_err(), "{damage}");
        assert!(layout.tidy().is_err());
        assert_eq!(fs::read(&pending)?, journal);
        assert_eq!(
            fs::read_to_string(&a)?,
            if damage == "unexpected" {
                "user"
            } else {
                "changed"
            }
        );
        assert_eq!(fs::read(&b)?, b"inserted");
    }
    fs::write(&a, b"changed")?;
    fs::write(&stock, b"stock")?;
    fs::remove_file(dir.join("old-0"))?;
    layout.recover()?;
    assert_eq!(fs::read(&a)?, b"stock");
    assert!(!b.exists() && !pending.exists());
    // The launcher could have stopped after moving the replacement aside,
    // or after restoring the old file but before deleting the intent.
    fs::rename(&a, dir.join("old-0"))?;
    fs::write(&pending, &journal)?;
    layout.recover()?;
    assert_eq!(fs::read(&a)?, b"stock");
    fs::write(&pending, &journal)?;
    layout.recover()?;
    layout.recover()?;
    layout.tidy()?;
    assert!(!dir.exists() && !pending.exists());
    assert_eq!(fs::read(&a)?, b"stock");
    assert_eq!(fs::read(&stock)?, b"stock");
    Ok(())
}

#[test]
fn unfinished_profile_is_recovered_before_cleanup() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let legacy = crate::engine::profile(root)?;
    let layout = crate::projects::profile(root, "amber")?;
    let pending = layout.base.join("pending.json");
    let id = random_id();
    let dir = layout.base.join("transactions").join(&id);
    fs::create_dir(&dir)?;
    let intent = serde_json::json!({"id":id,"addon":true,"old_addon":true,"ops":[]});
    fs::write(&pending, serde_json::to_vec(&intent)?)?;
    fs::create_dir(layout.addon())?;
    fs::write(layout.addon().join("new"), b"new")?;
    let trust = gw_session::Trust::load()?;
    assert!(crate::engine::needs_recovery(root));
    assert!(crate::engine::restore(root, &trust).is_err());
    assert!(pending.exists() && layout.addon().join("new").exists());
    fs::create_dir(dir.join("old-addon"))?;
    fs::write(dir.join("old-addon/old"), b"old")?;
    crate::engine::restore(root, &trust)?;
    assert!(!crate::engine::needs_recovery(root) && !dir.exists());
    assert_eq!(fs::read(layout.addon().join("old"))?, b"old");
    assert!(!legacy.addon().exists());
    assert!(crate::projects::pending(root)?.is_empty());
    Ok(())
}

#[test]
fn committed_profile_recovers_previous_reference_before_gc() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let layout = crate::projects::profile(root, "tundra")?;
    let old = Active {
        transaction: random_id(),
        manifest: digest("one"),
        channel: "testing".into(),
        generation: 1,
        ..Default::default()
    };
    let next = Active {
        transaction: random_id(),
        manifest: digest("two"),
        generation: 2,
        ..old.clone()
    };
    let tx = layout.base.join("transactions").join(&next.transaction);
    fs::create_dir(&tx)?;
    atomic(&tx.join("previous.json"), &serde_json::to_vec(&old)?)?;
    let intent =
        serde_json::json!({"id":next.transaction,"addon":false,"old_addon":false,"ops":[]});
    atomic(
        &layout.base.join("pending.json"),
        &serde_json::to_vec(&intent)?,
    )?;
    atomic(
        &layout.base.join("active.json"),
        &serde_json::to_vec(&next)?,
    )?;
    assert_eq!(crate::projects::pending(root)?, ["tundra"]);
    for _ in 0..2 {
        crate::projects::recover(root)?;
        assert_eq!(layout.current()?.manifest, next.manifest);
        assert_eq!(
            Active::read(&layout.base.join("previous.json"))?.manifest,
            old.manifest
        );
        assert!(!tx.exists() && !crate::engine::needs_recovery(root));
    }
    Ok(())
}

#[test]
fn optional_binary_restore_and_mismatch() -> Result<()> {
    let home = tempfile::tempdir()?;
    let game = tempfile::tempdir()?;
    let layout = Layout::new(game.path(), home.path())?;
    let target = "bin/win64/icudtl.dat";
    let f = safe_join(game.path(), target, true)?;
    fs::write(&f, b"original")?;
    let hash = digest("new");
    fs::write(layout.objects().join(format!("{hash}.bin")), b"new")?;
    let mut desired = Active {
        transaction: random_id(),
        generation: 1,
        channel: "production".into(),
        manifest: digest("metadata"),
        ..Default::default()
    };
    desired.components.insert(
        target.into(),
        gwp::ComponentFile {
            target: target.into(),
            original: Some(digest("wrong")),
            asset: Asset {
                size: 3,
                sha256: hash,
                urls: vec![],
            },
        },
    );
    let cancel = CancellationToken::new();
    assert!(
        layout
            .commit(&Active::default(), &desired, None, &cancel, None)
            .is_err()
    );
    assert_eq!(fs::read(&f)?, b"original");
    assert_eq!(fs::read_dir(layout.base.join("transactions"))?.count(), 0);
    desired.components.get_mut(target).unwrap().original = Some(digest("original"));
    layout.commit(&Active::default(), &desired, None, &cancel, None)?;
    assert_eq!(fs::read(&f)?, b"new");
    let mut disabled = desired.clone();
    disabled.components.clear();
    disabled.transaction = random_id();
    layout.commit(&desired, &disabled, None, &cancel, None)?;
    assert_eq!(fs::read(&f)?, b"original");
    Ok(())
}

#[test]
fn native_package_profile_and_steam_recovery() -> Result<()> {
    use crate::engine;
    let home = tempfile::tempdir()?;
    let stock = tempfile::tempdir()?;
    let root = home.path();
    let steam = stock.path();
    let game = steam_fixture(steam)?;
    let path = "bin/win64/demo.dat";
    let actual = safe_join(&game.directory, path, true)?;
    fs::write(&actual, b"stock")?;
    let layout = engine::profile(root)?;
    let key = SigningKey::from_bytes(&[42; 32]);
    let server_key = SigningKey::from_bytes(&[43; 32]);
    let trust = gw_session::Trust {
        origin: "https://grailwar.ru".into(),
        manifest_keys: vec![hex::encode(server_key.verifying_key().as_bytes())],
        package_keys: vec![hex::encode(key.verifying_key().as_bytes())],
        updater_key: String::new(),
        mirrors: vec![],
    };
    let opts = Options {
        id: "demo".into(),
        title: "Demo".into(),
        category: "native".into(),
        version: 1,
        module: Some(serde_json::from_value(serde_json::json!({
            "format_version":2,"name":"Demo","description":"","required":true,"enabled_by_default":true,"dependencies":[],"conflicts":[],"architecture":"x86_64","builds":["42"],"originals":{(path):digest("stock")}
        }))?),
        ..Default::default()
    };
    let disk = root.join("source.dat");
    fs::write(&disk, b"package")?;
    let pkg = Builder {
        options: &opts,
        directory: &layout.objects(),
        signer: &key,
        secret: None,
        progress: &|_, _, _| Ok(()),
    }
    .build(
        &[gwp::Source {
            name: path.into(),
            disk,
        }],
        None,
    )?;
    let mut file = pkg.component(&pkg.files[0]).unwrap();
    file.original = None;
    let mut m = Manifest {
        generation: 1,
        channel: "production".into(),
        runtime: "0.1.0".into(),
        min_launcher: "0.1.0".into(),
        schema: 1,
        packages: vec![pkg],
        components: vec![],
    };
    let prefs = BTreeMap::from([("demo".into(), false)]);
    assert!(m.select_modules(&prefs, Some("43")).is_err());
    let envelope = Envelope::sign(&m, &server_key)?;
    let selection = Selection::resolve(&mut m, &envelope, &prefs, "42")?;
    assert_eq!(m.packages.len(), 1);
    let mut untrusted = trust.clone();
    untrusted.package_keys.clear();
    assert!(untrusted.package_keys(&m).is_err());
    untrusted.package_keys = trust.manifest_keys.clone();
    assert!(untrusted.package_keys(&m).is_err());
    assert_eq!(trust.package_keys(&m)?, [key.verifying_key()]);
    let raw = serde_json::to_vec(&envelope)?;
    let id = digest(&raw);
    let manifest = Activation {
        layout: layout.clone(),
        old: layout.current()?,
        manifest: m,
        catalogs: vec![],
        keys: Keys {
            signing: vec![key.verifying_key()],
            ..Default::default()
        },
        full: true,
        components: Selected::from([(path.into(), file)]),
        notify: Arc::new(|_| {}),
        cancel: CancellationToken::new(),
    }
    .apply(&id, &raw)?;
    let installed = Installed {
        manifest,
        selection,
        envelope_id: id,
        components: BTreeMap::from([(path.into(), digest("package"))]),
    };
    assert_eq!(fs::read(&actual)?, b"stock");
    for (build, state) in [("43", 4), ("42", 6), ("+42", 4), ("12345678901234567", 4)] {
        record(steam, build, state)?;
        assert!(engine::attach(root, &game, &installed, &trust).is_err());
        assert_eq!(fs::read(&actual)?, b"stock");
        assert!(!game.directory.join(".grailwar-platform").exists());
    }
    record(steam, "42", 4)?;
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    for preload in [false, true] {
        let err =
            crate::steam::play(&game, "127.0.0.1:27015".parse()?, preload, &cancelled).unwrap_err();
        assert_eq!(err.to_string(), "Запуск отменён.");
    }
    for _ in 0..2 {
        engine::attach(root, &game, &installed, &trust)?;
        assert_eq!(fs::read(&actual)?, b"package");
        engine::restore(root, &trust)?;
        engine::restore(root, &trust)?;
        assert_eq!(fs::read(&actual)?, b"stock");
        assert_eq!(fs::read(layout.game.join(path))?, b"package");
    }
    engine::attach(root, &game, &installed, &trust)?;
    let backup = game
        .directory
        .join(".grailwar-platform/stock")
        .join(digest("stock"));
    fs::remove_file(&backup)?;
    assert!(engine::restore(root, &trust).is_err());
    assert_eq!(fs::read(&actual)?, b"package");
    assert!(engine::needs_recovery(root));
    fs::write(&actual, b"stock")?;
    engine::restore(root, &trust)?;
    assert_eq!(fs::read(&actual)?, b"stock");
    assert!(!engine::needs_recovery(root));
    engine::attach(root, &game, &installed, &trust)?;
    fs::write(&actual, b"updated by Steam")?;
    engine::restore(root, &trust)?;
    assert_eq!(fs::read(&actual)?, b"updated by Steam");
    assert_eq!(fs::read(&backup)?, b"stock");
    assert!(!engine::needs_recovery(root));
    Ok(())
}

#[test]
fn legacy_and_modular_requests_match_the_signed_release() -> Result<()> {
    use serde_json::json;
    let server = serde_json::from_value(json!({
        "id":"a","address":"127.0.0.1:27015","state":"LOBBY","age":0,
        "channel":"development","generation":1,"play":{"kind":"admin","event":0}
    }))?;
    let legacy: Envelope =
        serde_json::from_str(include_str!("../../../gwp/vectors/v1/raw.envelope.json"))?;
    let key = gwp::public(include_str!("../../../gwp/vectors/v1/sign.pub"))?;
    let mut m = legacy.verify(&[key], "development", 1)?;
    let mut optional = m.packages[0].clone();
    optional.id = "optional".into();
    optional.title = "Optional".into();
    optional.category = "resources".into();
    optional.files[0].path = "materials/optional.png".into();
    optional.module = Some(serde_json::from_value(json!({
        "format_version":2,"name":"Optional","description":"","required":false,
        "enabled_by_default":true,"dependencies":[],"conflicts":[],"architecture":"any","builds":[]
    }))?);
    let mut mixed = m.clone();
    mixed.packages.push(optional);
    let signer = SigningKey::from_bytes(&[42; 32]);
    let modular = Envelope::sign(&mixed, &signer)?;
    let trust = gw_session::Trust {
        origin: "https://grailwar.ru".into(),
        manifest_keys: vec![
            hex::encode(key.as_bytes()),
            hex::encode(signer.verifying_key().as_bytes()),
        ],
        package_keys: vec![],
        updater_key: String::new(),
        mirrors: vec![],
    };
    let home = tempfile::tempdir()?;
    let releases = home.path().join("releases");
    fs::create_dir(&releases)?;
    let prefs = BTreeMap::from([("optional".into(), false)]);
    for (manifest, envelope, has_modules) in
        [(&mut m, &legacy, false), (&mut mixed, &modular, true)]
    {
        let selection = Selection::resolve(manifest, envelope, &prefs, "42")?;
        let hash = digest(STANDARD.decode(&envelope.payload)?);
        assert_eq!(manifest.packages.len(), 1);
        let mut content =
            json!({"channel":"development","generation":1,"device":"fixture","manifest":hash});
        let mut gate = json!({
            "channel":"development","generation":1,"device":"fixture","manifest":hash,
            "server":"a","event":0,"launcher":VERSION,"runtime":"0.1.0","build":"42","components":{}
        });
        if has_modules {
            content["modules"] = json!(["core"]);
            content["build"] = json!("42");
            gate["modules"] = json!(["core"]);
        }
        assert_eq!(
            selection.modules,
            has_modules.then(|| vec!["core".to_string()])
        );
        assert_eq!(selection.request(manifest, "fixture", "42"), content);
        let installed = Installed {
            manifest: manifest.clone(),
            selection,
            envelope_id: digest(serde_json::to_vec(envelope)?),
            components: BTreeMap::new(),
        };
        assert_eq!(
            Api::gate_request(&server, "fixture", &installed, "42")?,
            gate
        );
        let mut installed = installed;
        if has_modules {
            installed.selection.project_id = "snow".into();
            installed.selection.build_id = digest("snow release");
            let request = Api::gate_request(&server, "fixture", &installed, "42")?;
            assert_eq!(request["build_id"], installed.build_id());
            assert_eq!(request["adapter_id"], "gmod");
            assert_eq!(request["adapter_version"], 1);
            assert_eq!(request["manifest"], hash);
            let mut outdated = server.clone();
            outdated.generation += 1;
            assert!(Api::gate_request(&outdated, "fixture", &installed, "42").is_err());
        }
        fs::write(
            releases.join(format!("{}.json", installed.envelope_id)),
            serde_json::to_vec(envelope)?,
        )?;
        let mut active = Active {
            channel: manifest.channel.clone(),
            generation: manifest.generation,
            manifest: installed.envelope_id,
            ..Default::default()
        };
        assert_eq!(installed_release(home.path(), &active, &trust)?, *manifest);
        active.modules.insert("other".into(), digest("unexpected"));
        assert!(installed_release(home.path(), &active, &trust).is_err());
    }
    Ok(())
}

const RUNTIME: &str = "garrysmod/lua/bin/gmcl_grailwar_win64.dll";
const OPTIONAL: &str = "bin/win64/extra.ini";
const MAP: &str = "maps/test.bsp";

fn replace_preserving_stamp(path: &Path, bytes: &[u8]) -> Result<()> {
    let before = path.metadata()?;
    assert_eq!(before.len(), bytes.len() as u64);
    fs::write(path, bytes)?;
    fs::File::options()
        .write(true)
        .open(path)?
        .set_modified(before.modified()?)?;
    assert_eq!(path.metadata()?.modified()?, before.modified()?);
    Ok(())
}

#[test]
fn cache_checks_bytes_even_if_the_timestamp_is_restored() -> Result<()> {
    let home = tempfile::tempdir()?;
    let map = home.path().join("test.bsp");
    let hash = digest(b"map data");
    let verify = || verified_file(&map, 8, &hash, |_| Ok(()));
    assert!(!verify()?);
    fs::write(&map, b"map data")?;
    assert!(verify()?);
    replace_preserving_stamp(&map, b"replaced")?;
    assert!(!verify()?);
    Ok(())
}

#[test]
fn large_file_checks_and_cross_volume_copies_can_be_cancelled() -> Result<()> {
    let home = tempfile::tempdir()?;
    let map = home.path().join("test.bsp");
    let dst = home.path().join("copy.bsp");
    let size = gwp::BLOCK_SIZE as u64 + 1;
    fs::File::create_new(&map)?.set_len(size)?;
    let hash = gwp::file_hash(&map)?;
    for copy in [false, true] {
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        let report: Reporter = Arc::new(move |step| {
            assert_eq!(step.total, size);
            assert!(step.done < size);
            if step.done > 0 {
                stop.cancel();
            }
        });
        let mut meter = FileProgress::new("inspect", size, &report, &cancel);
        let result = if copy {
            crate::activation::copy_checked_with(&map, &dst, &hash, meter.file(size))
        } else {
            verified_file(&map, size, &hash, meter.file(size)).map(|_| ())
        };
        assert!(result.is_err() && cancel.is_cancelled());
        assert_eq!(fs::read_dir(home.path())?.count(), 1);
    }
    crate::activation::copy_checked_with(&map, &dst, &hash, |_| Ok(()))?;
    assert_eq!(gwp::file_hash(&dst)?, hash);
    Ok(())
}

/// Consume a pre-signed test release without any external service, production
/// credentials or changes to the user's Steam library.
#[cfg(windows)]
#[test]
#[ignore = "requires an external signed GWP fixture and x64 test DLL"]
fn signed_release_from_fixture() -> Result<()> {
    let fixture = std::path::PathBuf::from(
        std::env::var_os("GW_TEST_GWP_DIR").context("missing wire fixture")?,
    );
    let dll = std::env::var_os("GW_TEST_RUNTIME_DLL").context("missing test DLL")?;
    let expected = gwp::file_hash(dll)?;
    let trust = gw_session::Trust {
        origin: "https://grailwar.ru".into(),
        manifest_keys: vec![hex::encode(
            SigningKey::from_bytes(&[12; 32]).verifying_key().as_bytes(),
        )],
        package_keys: vec![hex::encode(
            SigningKey::from_bytes(&[7; 32]).verifying_key().as_bytes(),
        )],
        updater_key: String::new(),
        mirrors: vec![],
    };
    let envelope: Envelope = serde_json::from_slice(&fs::read(fixture.join("envelope.json"))?)?;
    let raw = serde_json::to_vec(&envelope)?;
    check_fixture(&fixture, &raw, &trust, Some(expected))
}

#[cfg(windows)]
#[test]
#[ignore = "requires a local signed control set and read-only access to the matching Steam installation"]
fn control_release_from_catalog() -> Result<()> {
    let fixture = std::path::PathBuf::from(
        std::env::var_os("GW_TEST_CATALOG_DIR").context("missing catalog fixture")?,
    );
    let objects = std::path::PathBuf::from(
        std::env::var_os("GW_TEST_CATALOG_OBJECTS").context("missing control set")?,
    );
    let mut trust = gw_session::Trust::load()?;
    trust.manifest_keys = vec![hex::encode(
        SigningKey::from_bytes(&[12; 32]).verifying_key().as_bytes(),
    )];
    let raw = fs::read(safe_join(&fixture, "control-release.json", false)?)?;
    check_fixture(&objects, &raw, &trust, None)
}

#[cfg(windows)]
pub(crate) fn control_game(
    steam: &Path,
    manifest: &Manifest,
    stock_cef: bool,
) -> Result<(Game, BTreeMap<String, String>)> {
    steam_fixture(steam)?;
    let build = &manifest
        .packages
        .iter()
        .find(|p| p.files.iter().any(|f| f.path == RUNTIME))
        .and_then(|p| p.module.as_ref())
        .context("missing Runtime")?
        .builds[0];
    record(steam, build, 4)?;
    let game = crate::steam::discover(Some(steam))?;
    // Populate only the temporary library with stock bytes for the CEF
    // rollback test. Never place those bytes in a package or a saved fixture.
    let mut originals = BTreeMap::new();
    if stock_cef {
        let stock = crate::steam::discover(None)?;
        assert_eq!(stock.build, game.build);
        for module in manifest.packages.iter().filter_map(|p| p.module.as_ref()) {
            originals.extend(module.originals.clone());
        }
        assert!(originals.contains_key("bin/win64/libcef.dll"));
        for (path, hash) in &originals {
            let src = safe_join(&stock.directory, path, false)?;
            assert_eq!(gwp::file_hash(&src)?, *hash);
            fs::copy(src, safe_join(&game.directory, path, true)?)?;
        }
    }
    Ok((game, originals))
}

#[cfg(windows)]
pub(crate) fn seed_objects(fixture: &Path, layout: &Layout, manifest: &Manifest) -> Result<()> {
    for package in &manifest.packages {
        let asset = &package.parts[0].asset;
        let source = safe_join(fixture, &format!("{}.gwp", package.id), false)?;
        assert_eq!(gwp::file_hash(&source)?, asset.sha256);
        fs::copy(
            source,
            layout.objects().join(format!("{}.gwp", asset.sha256)),
        )?;
    }
    Ok(())
}

#[cfg(windows)]
fn check_fixture(
    fixture: &Path,
    raw: &[u8],
    trust: &gw_session::Trust,
    dll: Option<String>,
) -> Result<()> {
    ensure!(!running()?, "Закройте игру перед проверкой.");
    let control = dll.is_none();
    let envelope: Envelope = serde_json::from_slice(raw)?;
    let mut manifest =
        envelope.verify(&trust.keys()?, "production", if control { 1 } else { 7 })?;
    let id = digest(raw);
    let home = tempfile::tempdir()?;
    let root = home.path();
    let steam = tempfile::tempdir()?;
    let (game, originals) = control_game(
        steam.path(),
        &manifest,
        control || std::env::var_os("GW_TEST_CEF").is_some(),
    )?;
    let boot: Bootstrap = serde_json::from_value(serde_json::json!({
        "protocol":crate::PROTOCOL,"servers":[],"news":[],"discord":gw_presence::Config::default(),
        "maintenance":false,"gmod_builds":[game.build],"updater":""
    }))?;
    let selection = Selection::resolve(&mut manifest, &envelope, &BTreeMap::new(), &game.build)?;
    let layout = crate::engine::profile(root)?;
    seed_objects(fixture, &layout, &manifest)?;
    let mut keys = Keys {
        signing: trust.package_keys(&manifest)?,
        ..Keys::default()
    };
    if !control {
        keys.add_secret(Secret::new([9; 32]));
    }
    let components = select(&manifest, &boot, &game)?;
    let expected = dll.unwrap_or_else(|| components[RUNTIME].asset.sha256.clone());
    assert_eq!(components[RUNTIME].asset.sha256, expected);
    let hashes = components
        .iter()
        .map(|(path, c)| (path.clone(), c.asset.sha256.clone()))
        .collect();
    let manifest = Activation {
        layout: layout.clone(),
        old: layout.current()?,
        manifest,
        catalogs: vec![],
        keys,
        components,
        full: true,
        notify: Arc::new(|_| {}),
        cancel: CancellationToken::new(),
    }
    .apply(&id, raw)?;
    let installed = Installed {
        manifest,
        selection,
        envelope_id: id,
        components: hashes,
    };
    let target = game.directory.join(RUNTIME);
    assert!(!target.exists());
    if !control {
        assert_eq!(
            fs::read(layout.addon().join("materials/renamed.png"))?,
            b"new"
        );
    }
    assert_eq!(gwp::file_hash(layout.game.join(RUNTIME))?, expected);
    crate::engine::attach(root, &game, &installed, trust)?;
    assert_eq!(gwp::file_hash(&target)?, expected);
    for (path, hash) in &installed.components {
        assert_eq!(gwp::file_hash(game.directory.join(path))?, *hash);
    }
    let attached = game.directory.join(crate::activation::ADDON);
    // An opt-in snapshot lets the isolated engine lab load the actual files
    // attached by Launcher after this temporary Steam fixture is restored.
    // Never export modules, Lua, credentials, or the user's Steam directory.
    let export = if control {
        None
    } else {
        std::env::var_os("GW_TEST_EXPORT_ADDON").map(std::path::PathBuf::from)
    };
    let snapshot = export
        .as_ref()
        .map(|dir| tempfile::tempdir_in(dir.parent().unwrap_or(fixture)))
        .transpose()?;
    let mut shaders = 0;
    let mut footwork = 0;
    let mut resources = 0;
    for (name, entry) in installed.manifest.resolved() {
        if installed.components.contains_key(name) || name.ends_with(".lua") {
            continue;
        }
        let shader = name.ends_with(".vcs");
        let motion = name.starts_with("models/grailwar/motion/footwork.");
        resources += 1;
        if control || shader || motion {
            assert_eq!(
                gwp::file_hash(safe_join(&attached, name, false)?)?,
                entry.sha256
            );
            assert!(!game.directory.join("garrysmod").join(name).exists());
            shaders += usize::from(shader);
            footwork += usize::from(motion);
        }
        if let Some(snapshot) = &snapshot {
            let src = safe_join(&attached, name, false)?;
            let dest = safe_join(snapshot.path(), name, true)?;
            if fs::hard_link(&src, &dest).is_err() {
                let mut file = fs::File::create_new(dest)?;
                assert_eq!(
                    std::io::copy(&mut fs::File::open(src)?, &mut file)?,
                    entry.size
                );
            }
        }
    }
    if !control && (std::env::var_os("GW_TEST_CONTENT_ROOT").is_some() || export.is_some()) {
        assert_eq!((shaders, footwork), (13, 4));
    }
    assert!(crate::steam::pe64(&target, true)?);
    crate::engine::restore(root, trust)?;
    for path in installed.components.keys() {
        let file = game.directory.join(path);
        if let Some(hash) = originals.get(path) {
            assert_eq!(gwp::file_hash(file)?, *hash);
        } else {
            assert!(!file.try_exists()?, "orphaned native file {path}");
        }
    }
    assert!(!attached.join("shaders").exists());
    assert!(!attached.join("models/grailwar/motion").exists());
    assert!(!target.exists() && !crate::engine::needs_recovery(root));
    if control {
        assert!(!attached.exists());
        assert_eq!(resources, layout.current()?.files.len());
        println!(
            "Verified {} native files and {resources} resources. Restored {} originals and removed {} added files in temporary Steam library, build {}.",
            installed.components.len(),
            originals.len(),
            installed.components.len() - originals.len(),
            game.build
        );
    }
    if let (Some(snapshot), Some(export)) = (snapshot, export) {
        assert!(export.is_absolute() && !export.try_exists()?);
        fs::rename(snapshot.path(), export)?;
    }
    Ok(())
}

// Each fixture owns a temporary Steam library, profile and pair of test signers.
// The signed release is cached, so a connection to a remote service is never needed.
struct Modules {
    home: tempfile::TempDir,
    game: Game,
    api: Api,
    boot: Bootstrap,
    manifest: Manifest,
}
impl Modules {
    fn new() -> Result<Self> {
        let home = tempfile::tempdir()?;
        let root = home.path();
        let game = steam_fixture(root)?;
        fs::write(game.directory.join(OPTIONAL), b"original")?;
        let layout = crate::engine::profile(root)?;
        let signer = SigningKey::from_bytes(&[21; 32]);
        let server = SigningKey::from_bytes(&[22; 32]);
        let mut packages = Vec::new();
        for (id, path, required, bytes) in [
            ("runtime", RUNTIME, true, pe(true).to_vec()),
            ("map", MAP, true, b"map data".to_vec()),
            ("option", OPTIONAL, false, b"custom".to_vec()),
            (
                "styles",
                "materials/styles.png",
                false,
                b"optional material".to_vec(),
            ),
        ] {
            let disk = root.join(id);
            fs::write(&disk, bytes)?;
            let native = gwp::native_path(path);
            let deps: Vec<String> = if id == "styles" {
                vec!["option".into()]
            } else {
                vec![]
            };
            let meta = serde_json::json!({
                "format_version":2, "name":id, "description":"", "required":required, "enabled_by_default":true,
                "dependencies":deps, "conflicts":[], "architecture":"x86_64", "builds":["42"],
                "originals":if path == OPTIONAL {serde_json::json!({(path):digest("original")})} else {serde_json::json!({})}
            });
            let options = Options {
                id: id.into(),
                title: id.into(),
                category: if native { "native" } else { "resources" }.into(),
                dependencies: deps,
                module: Some(serde_json::from_value(meta)?),
                ..Default::default()
            };
            let mut pkg = Builder {
                options: &options,
                directory: &layout.objects(),
                signer: &signer,
                secret: None,
                progress: &|_, _, _| Ok(()),
            }
            .build(
                &[gwp::Source {
                    name: path.into(),
                    disk,
                }],
                None,
            )?;
            // Only completed .partial files are used to simulate resumption.
            pkg.parts[0].asset.urls = vec![format!("https://assets.invalid/{id}.gwp")];
            packages.push(pkg);
        }
        let manifest = Manifest {
            generation: 3,
            channel: "production".into(),
            runtime: "0.1.0".into(),
            min_launcher: "0.1.0".into(),
            schema: 1,
            packages,
            components: vec![],
        };
        let raw = serde_json::to_vec(&Envelope::sign(&manifest, &server)?)?;
        let boot = Bootstrap {
            protocol: crate::PROTOCOL,
            news: vec![],
            discord: Default::default(),
            maintenance: false,
            gmod_builds: Some(vec!["42".into()]),
            disabled: None,
            updater: String::new(),
            servers: vec![serde_json::from_value(serde_json::json!({
                "id":"a", "address":"127.0.0.1:27015","state":"LOBBY","age":0,
                "channel":"production","generation":3,"play":{"kind":"admin","event":0}
            }))?],
        };
        gw_session::seal(&root.join("launcher.bin"), &random_id())?;
        let mut api = Api::new(root, "launcher")?;
        api.trust = gw_session::Trust {
            origin: "https://127.0.0.1:1".into(),
            manifest_keys: vec![hex::encode(server.verifying_key().as_bytes())],
            package_keys: vec![hex::encode(signer.verifying_key().as_bytes())],
            updater_key: String::new(),
            mirrors: vec!["assets.invalid".into()],
        };
        Activation {
            old: layout.current()?,
            layout,
            manifest: manifest.clone(),
            catalogs: vec![],
            keys: Keys {
                signing: api.trust.package_keys(&manifest)?,
                ..Default::default()
            },
            components: select(&manifest, &boot, &game)?,
            full: true,
            notify: Arc::new(|_| {}),
            cancel: CancellationToken::new(),
        }
        .apply(&digest(&raw), &raw)?;
        Ok(Self {
            home,
            game,
            api,
            boot,
            manifest,
        })
    }

    fn update<'a>(&'a self, graphics: &'a Graphics) -> Update<'a> {
        Update {
            root: self.home.path(),
            game: &self.game,
            api: &self.api,
            bootstrap: &self.boot,
            server: &self.boot.servers[0],
            device: "fixture",
            graphics,
            limits: Limits::default(),
            full: false,
            notify: Arc::new(|_| {}),
            cancel: CancellationToken::new(),
        }
    }
}

impl Modules {
    fn second(&self, id: &str) -> Result<Layout> {
        let root = self.home.path();
        let layout = crate::projects::profile(root, id)?;
        let mut m = self.manifest.clone();
        m.generation = 1;
        let raw = serde_json::to_vec(&Envelope::sign(&m, &SigningKey::from_bytes(&[22; 32]))?)?;
        Activation {
            old: layout.current()?,
            layout: layout.clone(),
            manifest: m.clone(),
            catalogs: vec![digest("prior")],
            keys: Keys {
                signing: self.api.trust.package_keys(&m)?,
                ..Keys::default()
            },
            components: select(&m, &self.boot, &self.game)?,
            full: true,
            notify: Arc::new(|_| {}),
            cancel: CancellationToken::new(),
        }
        .apply(&digest(&raw), &raw)?;
        Ok(layout)
    }
}

#[cfg(windows)]
#[test]
fn project_cache_deduplicates() -> Result<()> {
    let f = Modules::new()?;
    let root = f.home.path();
    let first = crate::engine::profile(root)?;
    let before = first.objects().read_dir()?.count();
    let second = f.second("amber")?;
    assert_eq!(first.objects(), second.objects());
    assert_eq!(before, second.objects().read_dir()?.count());
    assert_ne!(first.addon(), second.addon());
    assert_eq!(
        crate::projects::version(root, "amber")?,
        Some((1, "production".into()))
    );
    assert_eq!(cached_version(root)?, Some((3, "production".into())));
    assert_eq!(
        Metadata::open(second.metadata_root())?.floor("production")?,
        1
    );
    fs::write(second.addon().join(MAP), b"changed")?;
    assert_eq!(fs::read(first.addon().join(MAP))?, b"map data");
    for bad in ["../other", "C:", "COM1", "con", "aux", "x.y", "a/b", "nul"] {
        assert!(crate::projects::profile(root, bad).is_err(), "{bad}");
    }
    Ok(())
}
#[cfg(windows)]
#[test]
fn uninstall_preserves_other_project() -> Result<()> {
    let f = Modules::new()?;
    let root = f.home.path();
    let second = f.second("amber")?;
    let saved = second.current()?;
    let user = second.game.join("notes.txt");
    fs::write(&user, b"mine")?;
    let old = crate::engine::profile(root)?.current()?;
    clean(root, &f.api.trust)?;
    assert_eq!(installed_release(root, &saved, &f.api.trust)?.generation, 1);
    crate::projects::remove(root, "amber", &f.api.trust)?;
    assert!(crate::projects::version(root, "amber")?.is_none());
    assert_eq!(fs::read(user)?, b"mine");
    clean(root, &f.api.trust)?;
    assert_eq!(installed_release(root, &old, &f.api.trust)?.generation, 3);
    for h in old.modules.values() {
        assert!(second.objects().join(format!("{h}.gwp")).is_file())
    }
    assert!(crate::engine::profile(root)?.addon().join(MAP).exists());
    Ok(())
}
#[cfg(windows)]
#[test]
fn profile_is_revalidated_after_a_junction_swap() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let foreign = root.join("foreign");
    fs::create_dir(&foreign)?;
    let layout = crate::projects::profile(root, "amber")?;
    let original = root.join("projects").join("amber");
    let moved = root.join("moved");
    fs::rename(&original, &moved)?;
    let result = std::process::Command::new("cmd.exe")
        .current_dir(root)
        .args(["/d", "/c", "mklink", "/J", r"projects\amber", "foreign"])
        .output()?;
    ensure!(
        result.status.success(),
        "Не удалось создать временную точку соединения: {:?}",
        String::from_utf8_lossy(&result.stderr)
    );
    let check = || -> Result<()> {
        assert!(layout.validate_storage().is_err());
        assert!(crate::projects::profile(root, "amber").is_err());
        assert!(crate::projects::version(root, "amber").is_err());
        assert!(clean(root, &gw_session::Trust::load()?).is_err());
        assert_eq!(foreign.read_dir()?.count(), 0);
        Ok(())
    };
    let verified = check();
    fs::remove_dir(original)?;
    verified
}

#[cfg(windows)]
#[test]
fn cleanup_retains_a_previous_generation_and_other_profiles_modules() -> Result<()> {
    let f = Modules::new()?;
    let root = f.home.path();
    let layout = f.second("amber")?;
    let catalogs = gwp::safe_directory(root, "projects/amber/catalogs")?;
    let previous_catalog = catalogs.join(format!("{}.json", digest("prior")));
    fs::write(&previous_catalog, b"prior")?;
    let original = layout.current()?;
    assert_eq!(original.catalogs, [digest("prior")]);
    let mut m = f.manifest.clone();
    m.generation = 2;
    m.packages.retain(|p| p.id != "option" && p.id != "styles");
    let raw = serde_json::to_vec(&Envelope::sign(&m, &SigningKey::from_bytes(&[22; 32]))?)?;
    Activation {
        old: original.clone(),
        layout: layout.clone(),
        manifest: m.clone(),
        catalogs: vec![digest("now")],
        keys: Keys {
            signing: f.api.trust.package_keys(&m)?,
            ..Keys::default()
        },
        components: select(&m, &f.boot, &f.game)?,
        full: true,
        notify: Arc::new(|_| {}),
        cancel: CancellationToken::new(),
    }
    .apply(&digest(&raw), &raw)?;
    let current_catalog = catalogs.join(format!("{}.json", digest("now")));
    fs::write(&current_catalog, b"now")?;
    assert_eq!(layout.current()?.catalogs, [digest("now")]);
    let stale = catalogs.join(format!("{}.json", digest("old")));
    fs::write(&stale, b"stale catalog")?;
    let personal = catalogs.join("notes.json");
    fs::write(&personal, b"notes")?;
    let other = gwp::safe_directory(root, "projects/other/catalogs")?;
    let unopened = other.join(previous_catalog.file_name().unwrap());
    fs::write(&unopened, b"other project")?;
    let prior = Active::read(&layout.base.join("previous.json"))?;
    assert_eq!(prior.manifest, original.manifest);
    crate::projects::remove(root, "grailwar", &f.api.trust)?;
    assert!(clean(root, &f.api.trust)? >= 26);
    assert!(!stale.exists() && !unopened.exists());
    assert_eq!(fs::read(&personal)?, b"notes");
    assert_eq!(fs::read(&previous_catalog)?, b"prior");
    assert_eq!(fs::read(&current_catalog)?, b"now");
    assert_eq!(clean(root, &f.api.trust)?, 0);
    assert_eq!(installed_release(root, &prior, &f.api.trust)?.generation, 1);
    for hash in prior.modules.values() {
        assert!(layout.objects().join(format!("{hash}.gwp")).is_file());
    }
    let record = layout.base.join("previous.json");
    let mut broken = serde_json::to_value(&prior)?;
    broken.as_object_mut().unwrap().remove("catalogs");
    fs::write(&record, serde_json::to_vec(&broken)?)?;
    fs::write(&stale, b"untouched")?;
    assert_eq!(clean(root, &f.api.trust)?, 0);
    assert!(stale.exists(), "preserve pre-index profile descriptors");
    broken["catalogs"] = serde_json::json!(["../outside"]);
    fs::write(&record, serde_json::to_vec(&broken)?)?;
    assert!(clean(root, &f.api.trust).is_err());
    assert!(stale.exists());
    fs::write(record, b"invalid")?;
    let orphan = layout.objects().join(format!("{}.gwp", random_id()));
    fs::write(&orphan, b"unknown")?;
    assert!(clean(root, &f.api.trust).is_err());
    assert!(orphan.exists());
    Ok(())
}

#[test]
fn cleanup_rejects_a_linked_catalog_directory_before_removing_objects() -> Result<()> {
    let home = tempfile::tempdir()?;
    let root = home.path();
    let outside = tempfile::tempdir()?;
    let target = outside.path().join(format!("{}.json", digest("private")));
    fs::write(&target, b"private")?;
    let objects = gwp::safe_directory(root, "objects")?;
    let orphan = objects.join(format!("{}.bin", random_id()));
    fs::write(&orphan, b"not reached")?;
    let project = gwp::safe_directory(root, "projects/amber")?;
    let link = project.join("catalogs");
    #[cfg(windows)]
    ensure!(
        std::process::Command::new("cmd.exe")
            .current_dir(&project)
            .args(["/d", "/c", "mklink", "/J", "catalogs"])
            .arg(outside.path())
            .output()?
            .status
            .success()
    );
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.path(), &link)?;
    let result = clean(root, &gw_session::Trust::load()?);
    #[cfg(windows)]
    fs::remove_dir(&link)?;
    #[cfg(unix)]
    fs::remove_file(&link)?;
    assert!(result.is_err());
    assert_eq!(fs::read(target)?, b"private");
    assert!(orphan.is_file());
    Ok(())
}
#[cfg(windows)]
#[test]
fn failed_update_keeps_previous_install() -> Result<()> {
    let f = Modules::new()?;
    let layout = f.second("amber")?;
    let prior = layout.current()?;
    let mut m = f.manifest.clone();
    m.generation = 2;
    let raw = serde_json::to_vec(&Envelope::sign(&m, &SigningKey::from_bytes(&[22; 32]))?)?;
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let update = Activation {
        old: prior.clone(),
        layout: layout.clone(),
        manifest: m.clone(),
        catalogs: vec![digest("next")],
        keys: Keys {
            signing: f.api.trust.package_keys(&m)?,
            ..Keys::default()
        },
        components: select(&m, &f.boot, &f.game)?,
        full: true,
        notify: Arc::new(move |p| {
            if p.phase == "activate" {
                trigger.cancel()
            }
        }),
        cancel,
    };
    assert!(update.apply(&digest(&raw), &raw).is_err());
    layout.recover()?;
    assert_eq!(layout.current()?.transaction, prior.transaction);
    assert_eq!(fs::read(layout.addon().join(MAP))?, b"map data");
    assert_eq!(
        Metadata::open(layout.metadata_root())?.floor("production")?,
        1
    );
    Ok(())
}

#[cfg(windows)]
#[tokio::test]
async fn repair_cached_modules_and_remove_only_disabled_files() -> Result<()> {
    let f = Modules::new()?;
    let prefs = Graphics::default();
    let update = f.update(&prefs);
    let root = f.home.path();
    let layout = crate::engine::profile(root)?;
    let original = layout.current()?;
    assert_eq!(original.modules.len(), 4);
    let objects = layout.objects();
    let object = |id: &str| objects.join(format!("{}.gwp", original.modules[id]));
    let runtime = layout.game.join(RUNTIME);
    let bin = objects.join(format!("{}.bin", digest(pe(true))));
    let map = layout.addon().join(MAP);
    let first = update.execute().await?;
    assert_eq!(first.manifest, f.manifest);
    assert_eq!(layout.current()?.transaction, original.transaction);
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let reporter: Reporter = Arc::new(move |step| {
        if step.phase == "activate" && step.done > 0 {
            stop.cancel();
        }
    });
    assert!(
        crate::engine::attach_with(root, &f.game, &first, &f.api.trust, &reporter, &cancel)
            .is_err()
    );
    assert!(cancel.is_cancelled() && !f.game.directory.join(RUNTIME).exists());
    assert_eq!(fs::read(f.game.directory.join(OPTIONAL))?, b"original");
    crate::engine::restore(root, &f.api.trust)?;
    assert!(!crate::engine::needs_recovery(root));
    replace_preserving_stamp(&map, b"replaced")?;
    assert!(crate::engine::attach(root, &f.game, &first, &f.api.trust).is_err());
    assert!(!f.game.directory.join(RUNTIME).exists());
    crate::engine::restore(root, &f.api.trust)?;
    let repaired = update.execute().await?;
    assert_eq!(repaired.envelope_id, first.envelope_id);
    assert_eq!(fs::read(&map)?, b"map data");
    assert_ne!(layout.current()?.transaction, original.transaction);
    let mut stale = f.manifest.clone();
    stale.packages[0].parts[0].asset.sha256 = digest("next");
    assert_eq!(
        module_status(root, &stale)?["runtime"],
        "Доступно обновление"
    );
    let repair = object("runtime");
    fs::copy(&repair, repair.with_extension("gwp.partial"))?;
    fs::write(&repair, b"corrupt")?;
    assert_eq!(
        module_status(root, &f.manifest)?["runtime"],
        "Нужно восстановить"
    );
    fs::write(&runtime, b"damaged")?;
    fs::write(&bin, b"damaged")?;
    fs::remove_file(&map)?;
    let restored = update.execute().await?;
    assert_eq!(restored.envelope_id, first.envelope_id);
    assert_eq!(gwp::file_hash(repair)?, original.modules["runtime"]);
    assert_eq!(fs::read(&runtime)?, pe(true));
    assert_eq!(fs::read(&bin)?, pe(true));
    assert_eq!(fs::read(&map)?, b"map data");
    assert_eq!(
        fs::read(layout.base.join("recovered").join(digest("damaged")))?,
        b"damaged"
    );
    assert_eq!(module_status(root, &f.manifest)?["runtime"], "Установлен");
    fs::write(&runtime, b"incorrect")?;
    fs::write(&map, b"bad")?;
    update.execute().await?;
    assert_eq!(fs::read(&runtime)?, pe(true));
    assert_eq!(fs::read(&map)?, b"map data");
    let mut modified = Graphics::default();
    modified.modules.insert("option".into(), false);
    let unchanged = layout.current()?.transaction;
    assert!(f.update(&modified).execute().await.is_err());
    assert_eq!(layout.current()?.transaction, unchanged);
    assert!(object("option").exists());
    modified.modules.insert("styles".into(), false);
    modified.modules.insert("runtime".into(), false);
    let only_required = f.update(&modified).execute().await?;
    assert_eq!(only_required.manifest.packages.len(), 2);
    let body = Api::gate_request(
        &f.boot.servers[0],
        update.device,
        &only_required,
        &f.game.build,
    )?;
    assert_eq!(body["modules"], serde_json::json!(["runtime", "map"]));
    assert_eq!(body["manifest"], first.selection.payload_hash);
    assert_eq!(only_required.components.len(), 1);
    assert!(only_required.components.contains_key(RUNTIME));
    assert!(!layout.game.join(OPTIONAL).exists());
    assert!(!layout.addon().join("materials/styles.png").exists());
    assert!(!object("option").exists() && !object("styles").exists());
    assert!(!objects.join(format!("{}.bin", digest("custom"))).exists());
    assert_eq!(layout.base.join("transactions").read_dir()?.count(), 0);
    assert_eq!(fs::read(f.game.directory.join(OPTIONAL))?, b"original");
    assert!(!module_status(root, &f.manifest)?.contains_key("styles"));
    // A repeat check cannot try to fetch disabled packages.
    f.update(&modified).execute().await?;
    let orphan = objects.join(format!("{}.gwp.partial", random_id()));
    let user = objects.join("notes.txt");
    let old_release = root.join("releases").join(format!("{}.json", random_id()));
    fs::write(&orphan, b"unused")?;
    fs::write(&old_release, b"stale")?;
    fs::write(&user, b"mine")?;
    assert_eq!(clean(root, &f.api.trust)?, 11);
    assert!(!orphan.exists() && !old_release.exists());
    assert!(object("runtime").exists() && object("map").exists() && bin.exists());
    assert_eq!(fs::read(user)?, b"mine");
    assert_eq!(fs::read(&map)?, b"map data");
    assert_eq!(cached_version(root)?, Some((3, "production".into())));
    crate::engine::attach(root, &f.game, &only_required, &f.api.trust)?;
    assert!(clean(root, &f.api.trust).is_err());
    assert_eq!(fs::read(f.game.directory.join(OPTIONAL))?, b"original");
    crate::engine::restore(root, &f.api.trust)?;
    Ok(())
}

#[cfg(windows)]
#[tokio::test]
#[ignore = "owns the exclusive temporary GMod process fixture; run separately"]
async fn prepared_menu_recheck() -> Result<()> {
    let f = Modules::new()?;
    let prefs = Graphics::default();
    let update = f.update(&prefs);
    let installed = update.execute().await?;
    let root = f.home.path();
    crate::engine::attach(root, &f.game, &installed, &f.api.trust)?;
    crate::standby::exercise(&update, &installed).await?;
    crate::engine::restore(root, &f.api.trust)?;
    assert_eq!(fs::read(f.game.directory.join(OPTIONAL))?, b"original");
    assert!(!f.game.directory.join(RUNTIME).exists());
    Ok(())
}

#[cfg(windows)]
#[tokio::test]
async fn gmod_foreign_bootstrap() -> Result<()> {
    let f = Modules::new()?;
    let root = f.home.path();
    let installed = f.update(&Graphics::default()).execute().await?;
    let path = safe_join(&f.game.directory, gwp::CEF_BOOTSTRAP, true)?;
    fs::write(&path, pe(false))?;
    assert!(crate::engine::attach(root, &f.game, &installed, &f.api.trust).is_err());
    assert_eq!(fs::read(path)?, pe(false));
    assert!(!f.game.directory.join(RUNTIME).exists());
    assert_eq!(fs::read(f.game.directory.join(OPTIONAL))?, b"original");
    Ok(())
}

#[cfg(windows)]
#[tokio::test]
async fn gmod_crash_restore() -> Result<()> {
    let f = Modules::new()?;
    let root = f.home.path();
    let installed = f.update(&Graphics::default()).execute().await?;
    crate::engine::attach(root, &f.game, &installed, &f.api.trust)?;
    assert!(crate::engine::needs_recovery(root));
    // A user returning after a crash can request another operation before
    // the UI watcher starts. There must be no attached files from the last run.
    f.update(&Graphics::default()).execute().await?;
    assert!(!crate::engine::needs_recovery(root));
    assert!(!f.game.directory.join(RUNTIME).exists());
    assert_eq!(fs::read(f.game.directory.join(OPTIONAL))?, b"original");
    Ok(())
}

#[cfg(windows)]
#[tokio::test]
async fn gmod_existing_install() -> Result<()> {
    let f = Modules::new()?;
    let root = f.home.path();
    atomic(&root.join("steam.json"), &serde_json::to_vec(&root)?)?;
    let context = crate::adapter::ProjectContext::legacy();
    let ready = context.inspect(root, Default::default())?;
    assert_eq!(ready.game.directory, f.game.directory);
    assert_eq!(ready.installed, Some((3, "production".into())));
    let prefs = Graphics::default();
    let update = f.update(&prefs);
    let prepared = context.prepare(&update, true, None).await?;
    let running = prepared.running().unwrap();
    assert_eq!(running.project(), "grailwar");
    assert_eq!(
        crate::uninstall::project_owner(root)?.as_deref(),
        Some("grailwar")
    );
    drop(prepared);
    assert_eq!(fs::read(f.game.directory.join(OPTIONAL))?, b"custom");
    assert!(crate::engine::restore(root, &f.api.trust).is_err());
    assert!(context.prepare(&update, true, None).await.is_err());
    assert!(crate::engine::needs_recovery(root));
    let receipt = root.join(crate::uninstall::RECEIPT);
    let mut record: serde_json::Value = gw_session::unseal(&receipt)?;
    record["project_id"] = "amber".into();
    gw_session::seal(&receipt, &record)?;
    assert!(running.finish(&f.api.trust).is_err());
    assert_eq!(fs::read(f.game.directory.join(OPTIONAL))?, b"custom");
    // An unmodified v1 installation receipt has no project field.
    record.as_object_mut().unwrap().remove("project_id");
    gw_session::seal(&receipt, &record)?;
    running.finish(&f.api.trust)?;
    drop(running);
    assert_eq!(fs::read(f.game.directory.join(OPTIONAL))?, b"original");
    assert!(!crate::engine::needs_recovery(root));
    assert!(
        context
            .prepare(&update, false, None)
            .await?
            .running()
            .is_none()
    );
    Ok(())
}
