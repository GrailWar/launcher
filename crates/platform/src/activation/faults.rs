//! Kill the test process inside the real commit, without running destructors.
//! Each subprocess creates a new fixture below the parent's temporary folder.
use super::*;
use gwp::digest;
use std::{cell::OnceCell, process::Command};

const FILE: &str = "bin/win64/engine.dat";
const RESOURCE: &str = "materials/snow.png";
const EXIT: i32 = 86;
thread_local! { static STOP: OnceCell<String> = const { OnceCell::new() }; }

pub(super) fn mark(stage: &str) {
    if STOP.with(|cell| cell.get().is_some_and(|s| s == stage)) {
        std::process::exit(EXIT);
    }
}

fn interrupt(root: &Path) -> Result<()> {
    let child = tempfile::tempdir_in(root)?;
    let layout = crate::projects::profile(child.path(), "snow")?;
    let _guard = crate::gmod::LibraryLock::acquire(&layout.game)?;
    fs::create_dir_all(layout.addon().join("materials"))?;
    fs::write(layout.addon().join(RESOURCE), b"old")?;
    fs::write(safe_join(&layout.game, FILE, true)?, b"stock")?;
    let old = Active {
        manifest: digest("first"),
        generation: 1,
        transaction: digest("one"),
        channel: "testing".into(),
        files: BTreeMap::from([(RESOURCE.into(), digest("old"))]),
        ..Default::default()
    };
    atomic(&layout.base.join("active.json"), &serde_json::to_vec(&old)?)?;
    let next = Active {
        manifest: digest("second"),
        generation: 2,
        transaction: digest("two"),
        channel: "testing".into(),
        files: BTreeMap::from([(RESOURCE.into(), digest("new"))]),
        components: BTreeMap::from([(
            FILE.into(),
            gwp::ComponentFile {
                target: FILE.into(),
                original: Some(digest("stock")),
                asset: gwp::Asset {
                    size: 7,
                    sha256: digest("payload"),
                    urls: vec![],
                },
            },
        )]),
        ..Default::default()
    };
    fs::write(
        layout.objects().join(format!("{}.bin", digest("payload"))),
        b"payload",
    )?;
    let (tx, path) = layout.stage(&next.transaction)?;
    fs::write(safe_join(&path, RESOURCE, true)?, b"new")?;
    STOP.with(|cell| {
        cell.set(std::env::var("GW_TEST_COMMIT_STAGE").unwrap())
            .unwrap()
    });
    layout.commit(&old, &next, Some(tx), &CancellationToken::new(), None)?;
    bail!("checkpoint was not reached")
}

#[test]
fn process_exit_between_journal_writes() -> Result<()> {
    const HOME: &str = "GW_TEST_COMMIT_PARENT";
    if let Some(parent) = std::env::var_os(HOME) {
        return interrupt(Path::new(&parent));
    }
    for stage in [
        "staged",
        "pending",
        "stock",
        "old-addon",
        "addon",
        "old-file",
        "new-file",
        "active",
        "previous",
        "done",
    ] {
        let parent = tempfile::tempdir()?;
        let output = Command::new(std::env::current_exe()?)
            .env(HOME, parent.path())
            .env("GW_TEST_COMMIT_STAGE", stage)
            .args([
                "--exact",
                "activation::faults::process_exit_between_journal_writes",
                "--nocapture",
            ])
            .output()?;
        assert_eq!(
            output.status.code(),
            Some(EXIT),
            "{stage}: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let root = parent.path().read_dir()?.next().unwrap()?.path();
        let path = root.join("projects/snow/installations/default");
        let _guard = crate::gmod::LibraryLock::acquire(&path)?;
        crate::projects::recover(&root)?;
        let layout = crate::projects::profile(&root, "snow")?;
        layout.recover()?;
        layout.tidy()?;
        assert!(!layout.base.join("pending.json").try_exists()?);
        assert_eq!(layout.base.join("transactions").read_dir()?.count(), 0);
        let committed = matches!(stage, "active" | "previous" | "done");
        assert_eq!(
            layout.current()?.generation,
            if committed { 2 } else { 1 },
            "{stage}"
        );
        assert_eq!(
            fs::read_to_string(path.join(FILE))?,
            if committed { "payload" } else { "stock" },
            "{stage}"
        );
        assert_eq!(
            fs::read_to_string(layout.addon().join(RESOURCE))?,
            if committed { "new" } else { "old" },
            "{stage}"
        );
        let previous = Active::read(&layout.base.join("previous.json"))?;
        assert_eq!(previous.generation, u64::from(committed), "{stage}");
    }
    Ok(())
}
