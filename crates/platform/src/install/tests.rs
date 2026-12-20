use super::*;
use gwp::{Builder, Options, SigningKey, scan_assets};
use std::sync::Arc;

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
        Activation {
            layout: layout.clone(),
            old,
            manifest: m,
            keys: Keys {
                signing: vec![key.verifying_key()],
                ..Keys::default()
            },
            full,
            components: Selected::new(),
            notify: Arc::new(|_| {}),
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
    assert!(layout.commit(&Active::default(), &desired, false).is_err());
    assert_eq!(fs::read(&f)?, b"original");
    desired.components.get_mut(target).unwrap().original = Some(digest("original"));
    layout.commit(&Active::default(), &desired, false)?;
    assert_eq!(fs::read(&f)?, b"new");
    layout.disable_optional()?;
    assert_eq!(fs::read(&f)?, b"original");
    Ok(())
}
