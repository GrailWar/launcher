use super::*;
use crate::{adapter::ProjectContext, api::ProjectCard};
use anyhow::Result;
use serde_json::{Value, json};
use std::fs;
use tokio_util::sync::CancellationToken;

fn draft() -> Value {
    let mut files = Vec::new();
    for (i, kind) in [
        "version",
        "client",
        "library",
        "natives",
        "asset_index",
        "asset",
        "resource_pack",
    ]
    .iter()
    .enumerate()
    {
        let id = if i == 6 { "pack" } else { kind };
        files.push(json!({
            "id":id, "kind":kind, "version":if i < 2 {"99.0.1"} else {"1.0"},
            "sha256":gwp::digest(id), "size":id.len(),
            "source":if i == 6 {"project"} else {"mojang"},
            "license_ref":if i == 6 {"test-permission"} else {"minecraft-eula"}
        }));
    }
    json!({"schema":2, "project_id":"enua", "adapter_id":"minecraft-java", "adapter_version":1,
        "game_version":"99.0.1", "java":{"version":"99.0.1+1","architecture":"x86_64"},
        "loader":"vanilla", "files":files})
}

fn plan(v: Value) -> Result<JavaPlan> {
    resolve_version("enua", &serde_json::to_vec(&v)?, "windows", "x86_64")
}

#[test]
fn java_plan_resolves_exact_version() -> Result<()> {
    let p = plan(draft())?;
    let report = p.report(None)?;
    assert_eq!(report.game_version, "99.0.1");
    assert_eq!(report.java_version, "99.0.1+1");
    assert_eq!(report.total_bytes, 47);
    assert_eq!(report.project_bytes, 4);
    assert_eq!(report.download_bytes, 47);
    assert_eq!(p.report(Some(&p))?.download_bytes, 0);
    assert_eq!(
        p.classpath(),
        ["libraries/library.jar", "client/client.jar"]
    );
    assert!(p.check_java("99.0.1+1", "x86_64").is_ok());
    assert!(p.check_java("99.0.1+2", "x86_64").is_err());
    assert!(p.check_java("99.0.1+1", "aarch64").is_err());
    let mut next = draft();
    next["files"][6]["sha256"] = json!(gwp::digest("next"));
    next["files"][6]["version"] = json!("1.1");
    assert_eq!(plan(next)?.report(Some(&p))?.download_bytes, 4);
    let raw = serde_json::to_vec(&draft())?;
    assert!(resolve_version("other", &raw, "windows", "x86_64").is_err());
    assert!(resolve_version("enua", &raw, "linux", "x86_64").is_err());
    assert!(resolve_version("enua", &raw, "windows", "x86").is_err());
    Ok(())
}

#[test]
fn reject_unknown_jvm_argument() {
    for name in [
        "jvm",
        "arguments",
        "jvm_args",
        "main_class",
        "classpath",
        "environment",
        "script",
        "token",
        "command",
        "java_path",
    ] {
        let mut recipe = draft();
        recipe[name] = json!(["-javaagent:extra.jar"]);
        let err = plan(recipe).err().expect("unrecognized input");
        assert!(!err.to_string().contains("extra.jar"));
    }
    for (key, value) in [
        ("version", "latest"),
        ("version", "21"),
        ("architecture", "x86"),
        ("executable", "java.exe"),
    ] {
        let mut v = draft();
        v["java"][key] = json!(value);
        assert!(plan(v).is_err());
    }
}

#[test]
fn reject_mod_outside_instance() {
    for (field, value) in [
        ("path", "user/saves/game/level.dat"),
        ("id", "../mods/file"),
        ("id", "con"),
        ("id", "foo:bar"),
        ("id", "mods\\example.jar"),
        ("url", "https://example.invalid"),
        ("kind", "mod"),
        ("kind", "natives"),
        ("version", "latest"),
        ("source", "mojang"),
        ("license_ref", ""),
        ("license_ref", "../agreement"),
    ] {
        let mut v = draft();
        v["files"][6][field] = json!(value);
        assert!(plan(v).is_err(), "{field}={value}");
    }
    let mut v = draft();
    v["loader"] = json!("unknown");
    assert!(plan(v).is_err());
}

#[test]
fn reject_ambiguous_java_draft() {
    let json = draft().to_string().replacen('{', "{\"schema\":2,", 1);
    assert!(resolve_version("enua", json.as_bytes(), "windows", "x86_64").is_err());
    for (i, field, value) in [
        (0, "version", json!("99.0.2")),
        (1, "source", json!("project")),
        (2, "size", json!(0)),
        (3, "id", json!("client")),
        (4, "sha256", json!("invalid")),
        (5, "kind", json!("version")),
        (6, "sha256", json!(gwp::digest("client"))),
    ] {
        let mut v = draft();
        v["files"][i][field] = value;
        assert!(plan(v).is_err(), "{i}: {field}");
    }
    for i in 0..6 {
        let mut v = draft();
        v["files"].as_array_mut().unwrap().remove(i);
        assert!(plan(v).is_err(), "missing {i}");
    }
}

#[test]
fn require_named_java_fields() {
    // A JSON array can deserialize into a derived Rust struct positionally.
    // The local document format permits named object members only.
    let mut v = draft();
    v["java"] = json!(["99.0.1+1", "x86_64"]);
    assert!(plan(v).is_err(), "positional Java profile");
    let mut v = draft();
    let pack = &v["files"][6];
    v["files"][6] = json!([
        pack["id"],
        pack["kind"],
        pack["source"],
        pack["version"],
        pack["sha256"],
        pack["size"],
        pack["license_ref"]
    ]);
    assert!(plan(v).is_err(), "positional object");
    let v = draft();
    let positional = json!([
        2,
        "enua",
        "minecraft-java",
        1,
        "99.0.1",
        v["java"],
        "vanilla",
        v["files"]
    ]);
    assert!(plan(positional).is_err(), "positional recipe");
    let mut v = draft();
    v["files"][6]["source"] = json!({"project":null});
    assert!(plan(v).is_err(), "non-string source");
    let mut v = draft();
    v["files"][6]["kind"] = json!({"resource_pack":null});
    assert!(plan(v).is_err(), "non-string file type");
}

#[test]
fn java_cache_uses_distinct_verified_bytes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut v = draft();
    let mut alias = v["files"][6].clone();
    alias["id"] = json!("twin");
    v["files"].as_array_mut().unwrap().push(alias);
    let plan = plan(v)?;
    let report = plan.report(None)?;
    assert_eq!(
        (report.files, report.total_bytes, report.project_bytes),
        (8, 47, 4)
    );
    let folder = root
        .path()
        .join("projects/enua/installations/default/managed/resourcepacks");
    fs::create_dir_all(&folder)?;
    fs::write(folder.join("twin.zip"), b"pack")?;
    let repair = plan.inspect_instance(root.path(), &CancellationToken::new())?;
    assert_eq!((repair.files.len(), repair.download_bytes), (7, 43));
    assert!(repair.files.iter().any(|file| file.id == "pack"));
    Ok(())
}

#[test]
fn java_probe_refuses_user_file_alias() -> Result<()> {
    let root = tempfile::tempdir()?;
    let instance = root.path().join("projects/enua/installations/default");
    let personal = instance.join("user/options.txt");
    let managed = instance.join("managed/resourcepacks");
    fs::create_dir_all(personal.parent().unwrap())?;
    fs::create_dir_all(&managed)?;
    fs::write(&personal, b"pack")?;
    fs::hard_link(&personal, managed.join("pack.zip"))?;
    let plan = plan(draft())?;
    assert!(
        plan.inspect_instance(root.path(), &CancellationToken::new())
            .is_err()
    );
    assert_eq!(fs::read(personal)?, b"pack");
    Ok(())
}

#[cfg(windows)]
#[test]
fn java_probe_refuses_managed_junction() -> Result<()> {
    let root = tempfile::tempdir()?;
    let instance = root.path().join("projects/enua/installations/default");
    let personal = instance.join("user/resourcepacks/pack.zip");
    fs::create_dir_all(personal.parent().unwrap())?;
    fs::write(&personal, b"pack")?;
    let result = std::process::Command::new("cmd.exe")
        .current_dir(&instance)
        .args(["/d", "/c", "mklink", "/J", "managed", "user"])
        .output()?;
    assert!(result.status.success());
    let check = plan(draft())?.inspect_instance(root.path(), &CancellationToken::new());
    fs::remove_dir(instance.join("managed"))?;
    assert!(check.is_err());
    assert_eq!(fs::read(personal)?, b"pack");
    Ok(())
}

#[test]
fn preserve_world_on_repair() -> Result<()> {
    let root = tempfile::Builder::new().prefix("Мои игры ").tempdir()?;
    let game = root.path().join("projects/enua/installations/default");
    let user = game.join("user");
    let p = plan(draft())?;
    let cancel = CancellationToken::new();
    let cold = p.inspect_instance(root.path(), &cancel)?;
    assert_eq!(cold.download_bytes, 47);
    assert!(!game.exists(), "an inspection created a new profile");
    for name in [
        "saves/world/level.dat",
        "screenshots/test.png",
        "options.txt",
        "options_accessibility.txt",
    ] {
        let path = user.join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, b"personal")?;
    }
    for file in &cold.files {
        let path = game.join("managed").join(&file.relative);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, &file.id)?;
    }
    assert!(p.inspect_instance(root.path(), &cancel)?.files.is_empty());
    let asset = game.join("managed/resourcepacks/pack.zip");
    fs::write(&asset, b"fail")?;
    let repair = p.inspect_instance(root.path(), &cancel)?;
    assert_eq!((repair.files.len(), repair.download_bytes), (1, 4));
    assert_eq!(repair.files[0].relative, "resourcepacks/pack.zip");
    assert_eq!(fs::read(&asset)?, b"fail", "review must be read only");
    assert_eq!(fs::read(user.join("saves/world/level.dat"))?, b"personal");
    assert_eq!(
        fs::read(user.join("options_accessibility.txt"))?,
        b"personal"
    );
    cancel.cancel();
    assert!(p.inspect_instance(root.path(), &cancel).is_err());
    Ok(())
}

#[test]
fn offline_cache_is_not_entitlement() -> Result<()> {
    let p = plan(draft())?;
    assert_eq!(p.report(Some(&p))?.download_bytes, 0);
    let mut card = ProjectCard {
        project_id: "enua".into(),
        game_id: "minecraft-java".into(),
        adapter_id: "minecraft-java".into(),
        name: "Enua".into(),
        game_name: "Minecraft Java Edition".into(),
        state: "preview".into(),
        revision: 1,
        cover: "enua".into(),
        cover_url: None,
        capabilities: vec![],
        channels: vec![],
    };
    assert!(ProjectContext::from_card(&card).is_err());
    card.state = "active".into();
    card.capabilities = vec!["assignment".into(), "sessions".into()];
    assert!(ProjectContext::from_card(&card).is_err());
    Ok(())
}
