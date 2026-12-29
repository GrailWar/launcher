use super::*;
use std::process::Command;

#[test]
fn gmod_shared_steam_lock() -> Result<()> {
    const ENV: &str = "GW_TEST_STEAM_LEASE";
    if let Some(dir) = std::env::var_os(ENV) {
        assert!(LibraryLock::acquire(Path::new(&dir)).is_err());
        return Ok(());
    }
    let home = tempfile::tempdir()?;
    let path = home.path().join("GarrysMod");
    fs::create_dir(&path)?;
    let alias = path.join("..").join("GarrysMod");
    let first = LibraryLock::acquire(&path)?;
    assert!(first.owns(&alias)?);
    assert!(LibraryLock::acquire(&alias).is_err());
    let other = tempfile::tempdir()?;
    let _other = LibraryLock::acquire(other.path())?;
    assert!(!first.owns(other.path())?);
    let child = Command::new(std::env::current_exe()?)
        .env(ENV, &alias)
        .args(["--exact", "gmod::tests::gmod_shared_steam_lock"])
        .output()?;
    ensure!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stdout)
    );
    drop(first);
    let _next = LibraryLock::acquire(&alias)?;
    assert_eq!(path.read_dir()?.count(), 0);
    Ok(())
}
