//! Write independent compatibility samples in a NEW directory.
//! Keys here are public test data. Never populate a launcher or site with them.
use anyhow::{Context, Result};
use gwp::*;
use std::{fs, path::PathBuf};
fn main() -> Result<()> {
    let output = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .context("provide a fresh directory")?,
    );
    fs::create_dir(&output)?;
    let signer = SigningKey::from_bytes(&[7; 32]);
    let secret = Secret::new([11; 32]);
    fs::write(
        output.join("sign.pub"),
        hex::encode(signer.verifying_key().as_bytes()),
    )?;
    for (name, data, key) in [
        ("raw", b"{\"ui\":\"GrailWar\"}\n".to_vec(), None),
        (
            "protected",
            b"return 'GrailWar'\n--"
                .iter()
                .copied()
                .chain(std::iter::repeat_n(b' ', 8192))
                .collect(),
            Some(&secret),
        ),
    ] {
        let path = if key.is_some() {
            "grailwar/gamemode/cl_vector.lua"
        } else {
            "cfg/client/ui.json"
        };
        let disk = output.join(format!("{name}.expected"));
        fs::write(&disk, data)?;
        let pkg = Builder {
            options: &Options {
                allow_scripts: key.is_some(),
                ..Options::default()
            },
            directory: &output,
            signer: &signer,
            secret: key,
            progress: &|_, _, _| Ok(()),
        }
        .build(
            &[Source {
                name: path.into(),
                disk,
            }],
            None,
        )?;
        let hash = &pkg.parts[0].asset.sha256;
        let part = output.join(format!("{hash}.gwp"));
        let reader = Reader::open(&part, &signer.verifying_key(), key)?;
        reader.verify()?;
        fs::write(
            output.join(format!("{name}.index.json")),
            serde_json::to_vec(reader.index())?,
        )?;
        let m = Manifest {
            schema: 1,
            channel: "development".into(),
            generation: 1,
            min_launcher: "0.1.0".into(),
            runtime: "0.1.0".into(),
            packages: vec![pkg],
            components: vec![],
        };
        fs::write(
            output.join(format!("{name}.envelope.json")),
            serde_json::to_vec(&Envelope::sign(&m, &signer)?)?,
        )?;
        println!("{name}: {}", part.display());
    }
    Ok(())
}
