use anyhow::Result;
use gwp::*;
use rand::{RngCore, SeedableRng, rngs::StdRng};
use std::{fs, io::Cursor, path::Path};
use tempfile::tempdir;

fn snapshot(pkg: Package) -> Manifest {
    Manifest {
        schema: 1,
        channel: "production".into(),
        generation: pkg.version,
        min_launcher: "0.1.0".into(),
        runtime: "0.1.0".into(),
        packages: vec![pkg],
        components: vec![],
    }
}
fn key() -> SigningKey {
    SigningKey::from_bytes(&[7; 32])
}
fn build(
    root: &Path,
    out: &Path,
    prev: Option<&Package>,
    secret: Option<&Secret>,
) -> Result<Package> {
    let options = Options {
        version: prev.map_or(1, |p| p.version + 1),
        part_mib: 5,
        ..Options::default()
    };
    Builder {
        options: &options,
        signer: &key(),
        secret,
        directory: out,
        progress: &|_, _, _| Ok(()),
    }
    .build(&scan_assets(root, &[])?.sources, prev)
}
#[test]
fn public_configuration_rejects_sensitive_or_invalid_json() -> Result<()> {
    let source = tempdir()?;
    let out = tempdir()?;
    let public = source.path().join("cfg/client");
    fs::create_dir_all(&public)?;
    fs::create_dir(source.path().join("grailwar"))?;
    fs::write(source.path().join("grailwar/builder.json"), b"{}")?;
    fs::write(source.path().join("cfg/server.json"), b"{}")?;
    let config = public.join("ui.json");
    fs::write(
        &config,
        br#"{"scale":1.0,"dynamic":[true,1,-1,null],"scheme":"dark","key":"W"}"#,
    )?;
    let selection = scan_assets(source.path(), &[])?;
    assert_eq!(selection.excluded.len(), 2);
    assert_eq!(build(source.path(), out.path(), None, None)?.files.len(), 1);
    for bad in [
        r#"{"window":[{"access_\u0074oken":"hidden"}]}"#,
        r#"{"name":"ghp_hidden","name":"ok"}"#,
        r#"{"nested":{"clientSecret":"hidden"}}"#,
        r#"{"signing_seed":"hidden","public_keys":[]}"#,
        r#"{"bridge":{"Key":"hidden","Server":"game","Origin":"https://example.org"}}"#,
        r#"{"values":["https:\/\/discord.com\/api\/webhooks\/hidden"]}"#,
        r#"{"dsn":"hidden"}"#,
        r#"{"ui":"invalid""#,
    ] {
        fs::write(&config, bad)?;
        let error = build(source.path(), out.path(), None, None).unwrap_err();
        assert!(!error.to_string().contains("hidden"));
    }
    Ok(())
}
#[test]
fn normalization_and_reparse_controls() -> Result<()> {
    for s in [
        "../escape",
        "a/../b",
        "x:/random",
        "/x",
        "//share/s",
        "c:\\abc",
        "a\0b",
        "a//b",
        "a./s",
        "a . /b",
        "a/:x",
        "NUL.png",
        "con",
        "COM1.lua",
        "X/PRN",
        "a/*",
        "aux.foo",
        "\\.\\b",
        "lpt¹.x",
        "x/./a",
    ] {
        assert!(checked_path(s).is_err(), "{s:?}");
    }
    assert_eq!(checked_path("MODELS\\A b.MDL")?, "models/a b.mdl");
    for s in [
        "sv_key.lua",
        "gamemode/init.lua",
        "../hack.lua",
        "server/a.lua",
        "api_secret.lua",
    ] {
        assert!(client_script(s).is_err(), "{s}")
    }
    let dir = tempdir()?;
    fs::create_dir(dir.path().join("materials"))?;
    fs::write(dir.path().join("materials/FACE.PNG"), [1])?;
    fs::write(dir.path().join("materials/api_token.png"), [1])?;
    fs::write(dir.path().join(".env"), [2])?;
    fs::write(dir.path().join("archive.psd"), [1])?;
    assert_eq!(scan_assets(dir.path(), &[])?.sources.len(), 1);
    assert!(
        scan_assets(dir.path(), &["**/*.png".to_owned()])?
            .sources
            .is_empty()
    );
    assert!(safe_join(dir.path(), "../x", true).is_err());
    Ok(())
}
#[test]
fn only_named_single_combo_source_shaders_can_be_installed() -> Result<()> {
    let dir = tempdir()?;
    let dst = tempdir()?;
    let path = "shaders/fxc/gw_alloy_ps30.vcs";
    let file = dir.path().join(path);
    fs::create_dir_all(file.parent().unwrap())?;
    for bad in [
        "shaders/fxc/vertexlitgeneric_ps30.vcs",
        "shaders/fxc/gw_unknown_ps30.vcs",
        "shaders/fxc/gw_alloy_ps20b.vcs",
        "shaders/fxc/gw_alloy_ps30.vcs.dll",
        "shaders/fxc/gw_alloy_ps30.hlsl",
        "shaders/fxc/gw_alloy_ps30/sub.vcs",
        "materials/gw_alloy_ps30.vcs",
    ] {
        assert!(!asset_allowed(bad), "{bad}");
    }
    let words: [u32; 18] = [
        6,
        1,
        1,
        0,
        0,
        2,
        123,
        0,
        48,
        u32::MAX,
        72,
        0,
        0x80000010,
        0,
        8,
        0xffff0300,
        65535,
        u32::MAX,
    ];
    let bytes = words
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect::<Vec<_>>();
    for index in [0, 32, 48, 56, 60, 64, 71] {
        let mut bad = bytes.clone();
        bad[index] ^= 1;
        fs::write(&file, bad)?;
        assert!(build(dir.path(), dst.path(), None, None).is_err());
    }
    fs::write(&file, &bytes)?;
    let secret = Secret::new([2; 32]);
    let package = build(dir.path(), dst.path(), None, Some(&secret))?;
    assert_eq!(package.files[0].path, path);
    let mut keys = Keys {
        signing: vec![key().verifying_key()],
        ..Keys::default()
    };
    keys.add_secret(secret);
    let vfs = Vfs::mount(dst.path(), &snapshot(package), &keys, 4)?;
    let addon = tempdir()?;
    vfs.materialize(path, addon.path())?;
    assert_eq!(fs::read(addon.path().join(path))?, bytes);
    Ok(())
}
#[test]
fn encrypted_chunked_map_incremental_repair() -> Result<()> {
    let dir = tempdir()?;
    let dst = tempdir()?;
    fs::create_dir_all(dir.path().join("maps"))?;
    fs::create_dir_all(dir.path().join("materials"))?;
    let map = dir.path().join("maps/large.bsp");
    let mut raw = vec![42u8; BLOCK_SIZE * 3 + 9];
    raw[BLOCK_SIZE - 1] = 23;
    raw[BLOCK_SIZE] = 48;
    fs::write(&map, &raw)?;
    fs::write(dir.path().join("materials/ui.png"), b"an image")?;
    let secret = Secret::new([2; 32]);
    let first = build(dir.path(), dst.path(), None, Some(&secret))?;
    assert_eq!(first.parts.len(), 3);
    let same = build(dir.path(), dst.path(), Some(&first), Some(&secret))?;
    assert_eq!(same.parts, first.parts);
    raw[BLOCK_SIZE * 2 + 10] = 43;
    fs::write(&map, &raw)?;
    let next = build(dir.path(), dst.path(), Some(&same), Some(&secret))?;
    assert_eq!(
        next.parts
            .iter()
            .zip(&first.parts)
            .filter(|(l, r)| l != r)
            .count(),
        1
    );
    let mut keys = Keys {
        signing: vec![key().verifying_key()],
        ..Keys::default()
    };
    assert!(Vfs::mount(dst.path(), &snapshot(next.clone()), &keys, 4).is_err());
    keys.add_secret(secret);
    let v = Vfs::mount(dst.path(), &snapshot(next.clone()), &keys, 4)?;
    let mut buf = [0; 4];
    assert_eq!(
        v.read("maps/large.bsp", BLOCK_SIZE as u64 - 2, &mut buf)?,
        4
    );
    assert_eq!(buf, [42, 23, 48, 42]);
    assert!(v.read("maps/large.bsp", u64::MAX, &mut buf).is_err());
    let out = tempdir()?;
    let existing = safe_join(out.path(), "maps/large.bsp", true)?;
    fs::write(&existing, b"previous")?;
    let mut positions = vec![];
    let cancelled = v.materialize_with("maps/large.bsp", out.path(), |n| {
        positions.push(n);
        anyhow::ensure!(n < BLOCK_SIZE as u64, "cancelled");
        Ok(())
    });
    assert_eq!(cancelled.unwrap_err().to_string(), "cancelled");
    assert_eq!(positions, [0, BLOCK_SIZE as u64]);
    assert_eq!(fs::read(&existing)?, b"previous");
    assert_eq!(fs::read_dir(out.path().join("maps"))?.count(), 1);
    v.materialize("maps/large.bsp", out.path())?;
    assert_eq!(fs::read(out.path().join("maps/large.bsp"))?, raw);
    drop(v);
    fs::remove_file(dir.path().join("materials/ui.png"))?;
    let newest = build(dir.path(), dst.path(), Some(&next), None)?;
    assert_eq!(
        diff(&next.files, &newest.files).removed,
        vec!["materials/ui.png"]
    );
    assert!(
        Vfs::mount(dst.path(), &snapshot(newest), &keys, 4)?
            .len("materials/ui.png")
            .is_err()
    );
    Ok(())
}
#[test]
fn invalid_index_wrong_key_tamper_and_compression() -> Result<()> {
    let dir = tempdir()?;
    let out = tempdir()?;
    fs::create_dir_all(dir.path().join("materials"))?;
    fs::write(dir.path().join("materials/a.vtf"), [1; 2048])?;
    let p = build(dir.path(), out.path(), None, None)?;
    let path = out.path().join(format!("{}.gwp", p.parts[0].asset.sha256));
    let bytes = fs::read(&path)?;
    let public = key().verifying_key();
    let reader = Reader::open(&path, &public, None)?;
    assert!(reader.index().blocks[0].zstd);
    reader.verify()?;
    drop(reader);
    assert!(
        read_index(
            &mut Cursor::new(&bytes),
            &SigningKey::from_bytes(&[4; 32]).verifying_key()
        )
        .is_err()
    );
    for end in (0..bytes.len()).step_by(7) {
        assert!(read_index(&mut Cursor::new(&bytes[..end]), &public).is_err());
    }
    for i in [
        0,
        8,
        11,
        bytes.len() - 64,
        bytes.len() - 68,
        bytes.len() - 74,
    ] {
        let mut bad = bytes.clone();
        bad[i] ^= 0xff;
        assert!(read_index(&mut Cursor::new(&bad), &public).is_err());
    }
    let mut bad = bytes.clone();
    bad[12] ^= 1;
    fs::write(&path, &bad)?;
    assert!(Reader::open(&path, &public, None)?.verify().is_err());
    let mut idx = read_index(&mut Cursor::new(bytes), &public)?.0;
    idx.blocks[0].offset = u64::MAX;
    assert!(idx.validate(1024).is_err());
    let fixed = build(dir.path(), out.path(), Some(&p), None)?;
    assert_ne!(p.parts, fixed.parts);
    Ok(())
}
#[test]
fn manifest_replay_conflict_and_ambiguity() -> Result<()> {
    let dir = tempdir()?;
    let out = tempdir()?;
    fs::create_dir(dir.path().join("materials"))?;
    fs::write(dir.path().join("materials/a.png"), [])?;
    let mut pkg = build(dir.path(), out.path(), None, None)?;
    let mut m = snapshot(pkg.clone());
    let signed = Envelope::sign(&m, &key())?;
    let trust = [key().verifying_key()];
    assert_eq!(signed.verify(&trust, "production", 1)?, m);
    assert!(signed.verify(&trust, "testing", 1).is_err());
    assert!(signed.verify(&trust, "production", 2).is_err());
    assert!(signed.verify(&[], "production", 1).is_err());
    pkg.id = "extra".into();
    m.packages.push(pkg);
    assert!(m.validate().is_err());
    m.packages[1].priority = 2;
    m.packages[1].dependencies = vec!["core".into()];
    m.validate()?;
    m.packages[0].dependencies = vec!["extra".into()];
    assert!(m.validate().is_err());
    Ok(())
}
#[test]
fn malformed_input_corpus() {
    let mut r = StdRng::seed_from_u64(756);
    for n in 0..2048 {
        let mut bytes = vec![0; n];
        r.fill_bytes(&mut bytes);
        if n > 80 && n % 2 == 0 {
            bytes[..12].copy_from_slice(&header(false));
            bytes[n - 68..n - 64].copy_from_slice(&((n - 80) as u32).to_le_bytes())
        }
        assert!(read_index(&mut Cursor::new(bytes), &key().verifying_key()).is_err());
    }
}
#[test]
fn changed_source_aborts_before_activation() -> Result<()> {
    let dir = tempdir()?;
    let out = tempdir()?;
    fs::create_dir(dir.path().join("materials"))?;
    let p = dir.path().join("materials/a.vmt");
    fs::write(&p, b"test")?;
    let o = Options::default();
    let sources = scan_assets(dir.path(), &[])?.sources;
    let snapshot = inspect(&sources, &o, &|_, _, _| Ok(()))?;
    fs::write(&p, b"bad!")?;
    let result = Builder {
        options: &o,
        signer: &key(),
        secret: None,
        directory: out.path(),
        progress: &|_, _, _| Ok(()),
    }
    .pack(snapshot, None);
    assert!(result.is_err());
    Ok(())
}

fn module_options() -> Result<Options> {
    Ok(Options {
        category: "resources".into(),
        module: Some(serde_json::from_value(serde_json::json!({
            "format_version":2, "name":"Core", "description":"", "required":true,
            "enabled_by_default":true, "dependencies":[], "conflicts":[], "architecture":"any",
            "builds":[], "directories":["materials/empty"]
        }))?),
        ..Default::default()
    })
}

#[test]
fn cef_bootstrap_is_limited_to_the_complete_required_module() -> Result<()> {
    let mut m = module_options()?.module.unwrap();
    m.architecture = "x86_64".into();
    m.builds = vec!["27128702".into()];
    m.directories.clear();
    let mut files = vec![Entry {
        path: CEF_BOOTSTRAP.into(),
        sha256: CEF_BOOTSTRAP_HASH.into(),
        size: CEF_BOOTSTRAP_SIZE,
        slots: vec![0],
    }];
    for name in [
        "grailwar_cef.dll",
        "libcef.dll",
        "html_chromium.dll",
        "icudtl.dat",
        "chrome_elf.dll",
        "v8_context_snapshot.bin",
        "resources.pak",
        "chrome_100_percent.pak",
        "chrome_200_percent.pak",
        "locales/ru.pak",
        "locales/en-us.pak",
        "libegl.dll",
        "libglesv2.dll",
        "d3dcompiler_47.dll",
        "dxcompiler.dll",
        "dxil.dll",
    ] {
        files.push(Entry {
            path: format!("bin/win64/{name}"),
            sha256: digest(name.as_bytes()),
            size: 1,
            slots: vec![0],
        });
    }
    let check = |meta: &Module, entries: &[Entry]| meta.validate("grailwar-cef", "native", entries);
    check(&m, &files)?;
    for i in 0..files.len() {
        let mut partial = files.clone();
        partial.remove(i);
        assert!(check(&m, &partial).is_err());
    }
    for path in [
        "bin/win64/other.exe",
        "bin/win64/GrailWar_cef.exe",
        "gmod_win64.exe",
    ] {
        assert!(!native_path(path));
    }
    assert!(m.validate("another", "native", &files).is_err());
    assert!(m.validate("grailwar-cef", "resources", &files).is_err());
    files[0].size += 1;
    assert!(check(&m, &files).is_err());
    files[0].size -= 1;
    files[0].sha256 = digest(b"other");
    assert!(check(&m, &files).is_err());
    files[0].sha256 = CEF_BOOTSTRAP_HASH.into();
    m.required = false;
    assert!(check(&m, &files).is_err());
    m.required = true;
    m.enabled_by_default = false;
    assert!(check(&m, &files).is_err());
    m.enabled_by_default = true;
    m.originals.insert(CEF_BOOTSTRAP.into(), digest(b"foreign"));
    assert!(check(&m, &files).is_err());
    Ok(())
}

#[test]
fn large_single_module_and_release_asset_limits() -> Result<()> {
    let m = module_options()?.module.unwrap();
    let mut entry = Entry {
        path: "maps/large.bsp".into(),
        size: MAX_MODULE_BYTES,
        sha256: digest("map"),
        slots: vec![0; MAX_MODULE_BYTES.div_ceil(BLOCK_SIZE as u64) as usize],
    };
    assert_eq!(MAX_MODULE_BYTES, 1920 << 20);
    m.validate("map", "resources", std::slice::from_ref(&entry))?;
    entry.size += 1;
    entry.slots.push(0);
    assert!(m.validate("map", "resources", &[entry]).is_err());
    let mut asset = Asset {
        size: (2 << 30) - 1,
        sha256: digest("gwp"),
        urls: vec![],
    };
    asset.validate()?;
    asset.size += 1;
    assert!(asset.validate().is_err());
    Ok(())
}

#[test]
fn cancellation_stops_large_file_scan_and_output_hash() -> Result<()> {
    let root = tempdir()?;
    let out = tempdir()?;
    let disk = root.path().join("test.bsp");
    fs::File::create_new(&disk)?.set_len(BLOCK_SIZE as u64 + 1)?;
    let src = Source {
        name: "maps/test.bsp".into(),
        disk,
    };
    let options = Options {
        compression: 0,
        ..module_options()?
    };
    let cancel = |phase: &str, done: u64, total: u64| {
        anyhow::ensure!(phase != "scan" || done == total, "cancel scan");
        Ok(())
    };
    let err = inspect(std::slice::from_ref(&src), &options, &cancel).unwrap_err();
    assert_eq!(err.root_cause().to_string(), "cancel scan");
    let signer = key();
    let builder = Builder {
        options: &options,
        signer: &signer,
        secret: None,
        directory: out.path(),
        progress: &|phase, done, total| {
            anyhow::ensure!(
                phase != "hash" || done == 0 || done == total,
                "cancel output"
            );
            Ok(())
        },
    };
    let err = builder.build(&[src], None).unwrap_err();
    assert_eq!(err.root_cause().to_string(), "cancel output");
    assert_eq!(fs::read_dir(out.path())?.count(), 0);
    Ok(())
}

#[test]
fn pack_and_rebuild_require_the_inspected_metadata() -> Result<()> {
    let root = tempdir()?;
    let out = tempdir()?;
    let signer = key();
    let options = module_options()?;
    let builder = Builder {
        options: &options,
        signer: &signer,
        secret: None,
        directory: out.path(),
        progress: &|_, _, _| Ok(()),
    };
    let disk = root.path().join("a.vmt");
    fs::write(&disk, br#"{"signing_seed":"not a public setting"}"#)?;
    let src = Source {
        name: "materials/a.vmt".into(),
        disk,
    };
    let files = inspect(&[src], &options, builder.progress)?;
    let pkg = builder.pack(files.clone(), None)?;
    let path = out
        .path()
        .join(format!("{}.gwp", pkg.parts[0].asset.sha256));
    let reader = Reader::open(&path, &signer.verifying_key(), None)?;
    for change in [
        "lua",
        "json",
        "size",
        "chunks",
        "hash",
        "slots",
        "duplicate",
    ] {
        let mut edited = files.clone();
        match change {
            "lua" => edited[0].meta.path = "lua/client.lua".into(),
            "json" => edited[0].meta.path = "cfg/client/ui.json".into(),
            "size" => edited[0].meta.size -= 1,
            "chunks" => edited[0].meta.size += BLOCK_SIZE as u64,
            "hash" => edited[0].meta.sha256 = digest(b"other"),
            "slots" => edited[0].meta.slots.push(1),
            _ => edited.push(files[0].clone()),
        }
        assert!(builder.pack(edited.clone(), None).is_err(), "{change}");
        assert!(builder.rebuild(edited, &reader).is_err(), "{change}");
        assert_eq!(fs::read_dir(out.path())?.count(), 1, "{change}");
    }
    reader.verify()?;
    Ok(())
}

#[test]
fn module_catalog_and_layout_are_authenticated() -> Result<()> {
    let root = tempdir()?;
    let out = tempdir()?;
    let signer = key();
    let files = root.path().join("materials");
    fs::create_dir(&files)?;
    let input = files.join("face.vtf");
    fs::write(&input, [42; 2048])?;
    let o = module_options()?;
    let builder = Builder {
        options: &o,
        directory: out.path(),
        signer: &signer,
        secret: None,
        progress: &|_, _, _| Ok(()),
    };
    for name in [
        "lua/client.lua",
        "materials/check.lua",
        "materials/check.lua/icon.png",
    ] {
        assert!(
            builder
                .build(
                    &[Source {
                        name: name.into(),
                        disk: input.clone()
                    }],
                    None
                )
                .is_err()
        );
    }
    let pkg = builder.build(&scan_assets(root.path(), &[])?.sources, None)?;
    let mut invalid = pkg.clone();
    invalid.files[0].path = "cfg/client/ui.json".into();
    for size in [0, (1 << 20) + 1] {
        invalid.files[0].size = size;
        assert!(invalid.validate().is_err());
    }
    invalid.files[0].size = 1 << 20;
    invalid.validate()?;
    let mut invalid = pkg.clone();
    for dir in [
        "materials/face.vtf",
        "materials/face.vtf/sub",
        "materials/sv_dir",
        "materials/x.lua",
        "materials/nul",
    ] {
        invalid.module.as_mut().unwrap().directories = vec![dir.into()];
        assert!(invalid.validate().is_err(), "{dir}");
    }
    let mut invalid = pkg.clone();
    invalid.module.as_mut().unwrap().icon = "data:image/png;base64,AAAA".into();
    assert!(invalid.validate().is_err());
    invalid.module.as_mut().unwrap().icon="data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=".into();
    invalid.validate()?;
    let mut overlap = snapshot(pkg.clone());
    let mut extra = pkg.clone();
    extra.id = "extra".into();
    extra.files[0].path = "materials/extra.vtf".into();
    extra.module.as_mut().unwrap().directories = vec![pkg.files[0].path.clone()];
    overlap.packages.push(extra);
    assert!(overlap.validate().is_err());
    let path = out
        .path()
        .join(format!("{}.gwp", pkg.parts[0].asset.sha256));
    let public = signer.verifying_key();
    let reader = Reader::open(&path, &public, None)?;
    reader.verify()?;
    let idx = reader.index();
    let end = idx
        .blocks
        .last()
        .map(|b| b.offset + u64::from(b.stored))
        .unwrap();
    let raw = fs::read(path)?;
    for mode in ["payload", "file", "compression", "slot", "offset"] {
        let mut bad = idx.clone();
        let cat = bad.catalog.as_mut().unwrap();
        match mode {
            "payload" => cat.data_sha256 = digest(b"false"),
            "file" => cat.files[0].sha256 = digest(b"false"),
            "compression" => cat.compression = Some(0),
            "slot" => cat.files[0].slots[0] += 1,
            _ => bad.blocks[0].offset += 1,
        }
        let bytes = serde_json::to_vec(&bad)?;
        let sig = signer.sign_index(&header(false), &bytes)?;
        let p = out.path().join("mutated.gwp");
        fs::write(
            &p,
            [
                &raw[..end as usize],
                &bytes,
                &(bytes.len() as u32).to_le_bytes(),
                &sig,
            ]
            .concat(),
        )?;
        assert!(
            Reader::open(&p, &public, None)
                .and_then(|r| r.verify())
                .is_err(),
            "{mode}"
        );
    }
    Ok(())
}

#[test]
fn signed_module_cannot_extract_private_json() -> Result<()> {
    let root = tempdir()?;
    let signer = key();
    let source = root.path().join("settings.json");
    fs::write(&source, b"{}")?;
    let opts = module_options()?;
    let package = Builder {
        options: &opts,
        signer: &signer,
        secret: None,
        directory: root.path(),
        progress: &|_, _, _| Ok(()),
    }
    .build(
        &[Source {
            name: "cfg/client/ui.json".into(),
            disk: source,
        }],
        None,
    )?;
    let path = root
        .path()
        .join(format!("{}.gwp", package.parts[0].asset.sha256));
    let public = signer.verifying_key();
    let mut idx = Reader::open(&path, &public, None)?.index().clone();
    let payload = br#"{"nested":{"signing_key":"sensitive"}}"#;
    let block = &mut idx.blocks[0];
    block.total = payload.len() as u64;
    block.size = payload.len() as u32;
    block.stored = block.size;
    block.hash = digest(payload);
    let catalog = idx.catalog.as_mut().unwrap();
    catalog.data_sha256 = block.hash.clone();
    catalog.files[0].size = block.total;
    catalog.files[0].sha256 = block.hash.clone();
    let raw = serde_json::to_vec(&idx)?;
    let header = header(false);
    let sig = signer.sign_index(&header, &raw)?;
    fs::write(
        &path,
        [
            &header[..],
            payload,
            &raw,
            &(raw.len() as u32).to_le_bytes(),
            &sig,
        ]
        .concat(),
    )?;
    let reader = Reader::open(&path, &public, None)?;
    let err = reader.block(0).unwrap_err();
    assert!(!err.to_string().contains("sensitive"));
    let mut visited = false;
    assert!(
        reader
            .verify_with(|_, _| {
                visited = true;
                Ok(())
            })
            .is_err()
    );
    assert!(!visited);
    Ok(())
}

#[test]
fn edit_reuses_only_unchanged_authenticated_blocks() -> Result<()> {
    let root = tempdir()?;
    let out = tempdir()?;
    let signer = key();
    let key = Secret::new([2; 32]);
    let mut o = module_options()?;
    let disk = root.path().join("demo.bsp");
    let mut data = vec![11; BLOCK_SIZE + 64];
    fs::write(&disk, &data)?;
    let source = Source {
        name: "maps/demo.bsp".into(),
        disk,
    };
    let build =
        |o: &Options, source: &Source, secret: &Secret, old: Option<&Reader>| -> Result<Reader> {
            let b = Builder {
                options: o,
                directory: out.path(),
                signer: &signer,
                secret: Some(secret),
                progress: &|_, _, _| Ok(()),
            };
            let input = std::slice::from_ref(source);
            let pkg = match old {
                Some(r) => b.rebuild(inspect(input, o, b.progress)?, r)?,
                None => b.build(input, None)?,
            };
            let path = out
                .path()
                .join(format!("{}.gwp", pkg.parts[0].asset.sha256));
            let r = Reader::open(&path, &signer.verifying_key(), Some(secret))?;
            r.verify()?;
            Ok(r)
        };
    let first = build(&o, &source, &key, None)?;
    assert!(first.index().blocks[0].zstd);
    data[BLOCK_SIZE] = 7;
    fs::write(&source.disk, &data)?;
    o.version += 1;
    o.module.as_mut().unwrap().description = "Updated".into();
    let next = build(&o, &source, &key, Some(&first))?;
    assert_eq!(first.index().blocks[0].nonce, next.index().blocks[0].nonce);
    assert_ne!(first.index().blocks[1].nonce, next.index().blocks[1].nonce);
    assert_eq!(next.block(1)?, &data[BLOCK_SIZE..]);
    o.version += 1;
    let other = build(&o, &source, &Secret::new([3; 32]), Some(&next))?;
    assert_ne!(next.index().blocks[0].nonce, other.index().blocks[0].nonce);
    o.compression = 0;
    let plain = build(&o, &source, &key, Some(&next))?;
    assert!(!plain.index().blocks[0].zstd);
    assert_ne!(next.index().blocks[0].nonce, plain.index().blocks[0].nonce);
    Ok(())
}
