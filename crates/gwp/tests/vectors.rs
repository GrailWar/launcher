//! Written once with the v1 writer. A reader change must still verify both samples.
use anyhow::Result;
use gwp::*;
use std::{fs, path::Path};
#[test]
fn golden_v1_cross_version_compatibility() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("vectors/v1");
    let public = public(&fs::read_to_string(root.join("sign.pub"))?)?;
    for name in ["raw", "protected"] {
        let get = |ext: &str| fs::read(root.join(format!("{name}.{ext}")));
        let expected = get("expected")?;
        let env: Envelope = serde_json::from_slice(&get("envelope.json")?)?;
        let m = env.verify(&[public], "development", 1)?;
        let pkg = &m.packages[0];
        let part = &pkg.parts[0].asset;
        let file = root.join(format!("{}.gwp", part.sha256));
        assert_eq!(file_hash(&file)?, part.sha256);
        let mut keys = Keys {
            signing: vec![public],
            ..Default::default()
        };
        let secret = (name == "protected").then(|| Secret::new([11; 32]));
        if let Some(key) = &secret {
            assert!(Reader::open(&file, &public, None).is_err());
            keys.add_secret(key.clone());
        }
        let reader = Reader::open(&file, &public, secret.as_ref())?;
        assert_eq!(serde_json::to_vec(reader.index())?, get("index.json")?);
        assert_eq!(reader.index().blocks[0].zstd, secret.is_some());
        reader.verify()?;
        let vfs = Vfs::mount(&root, &m, &keys, 4)?;
        let path = &pkg.files[0].path;
        let mut buf = vec![0; expected.len()];
        assert_eq!(vfs.read(path, 2, &mut buf)?, expected.len() - 2);
        assert_eq!(&buf[..expected.len() - 2], &expected[2..]);
        let mut buf = vec![];
        vfs.copy_to(path, &mut buf)?;
        assert_eq!(buf, expected);
        if name == "raw" {
            // The uncompressed, unencrypted writer is deterministic as well.
            let temp = tempfile::tempdir()?;
            let regenerated = Builder {
                options: &Options::default(),
                directory: temp.path(),
                signer: &SigningKey::from_bytes(&[7; 32]),
                secret: None,
                progress: &|_, _, _| Ok(()),
            }
            .build(
                &[Source {
                    name: path.clone(),
                    disk: root.join("raw.expected"),
                }],
                None,
            )?;
            assert_eq!(regenerated, *pkg);
        }
    }
    Ok(())
}
