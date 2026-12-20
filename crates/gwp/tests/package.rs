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
        br#"{"scale":1.0,"dynamic":[true,1,-1,null],"scheme":"dark"}"#,
    )?;
    let selection = scan_assets(source.path(), &[])?;
    assert_eq!(selection.excluded.len(), 2);
    assert_eq!(build(source.path(), out.path(), None, None)?.files.len(), 1);
    for bad in [
        r#"{"window":[{"access_\u0074oken":"hidden"}]}"#,
        r#"{"name":"ghp_hidden","name":"ok"}"#,
        r#"{"nested":{"clientSecret":"hidden"}}"#,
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
