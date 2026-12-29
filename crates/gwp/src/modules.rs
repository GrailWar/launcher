use crate::*;
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// GWP1 signed index extension. Paths are relative to the addon or game root.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Module {
    pub format_version: u16,
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub icon: String,
    pub required: bool,
    pub enabled_by_default: bool,
    pub dependencies: Vec<String>,
    pub conflicts: Vec<String>,
    pub architecture: String,
    pub builds: Vec<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub originals: BTreeMap<String, String>,
    #[serde(default)]
    pub directories: Vec<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    pub module: Module,
    /// Editor setting. Individual blocks can still be stored uncompressed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compression: Option<u8>,
    pub files: Vec<Entry>,
    pub data_sha256: String,
}

/// File paths cannot also be directories, including implicit parent directories.
pub fn validate_layout<'a>(
    files: impl IntoIterator<Item = &'a str>,
    directories: &[String],
) -> Result<()> {
    let mut names = BTreeSet::new();
    for path in files {
        ensure!(names.insert(path), "Повторяющийся файл: {path}");
    }
    let mut dirs = BTreeSet::new();
    for path in directories {
        ensure!(
            module_path(path) && !names.contains(path.as_str()) && dirs.insert(path.as_str()),
            "Недопустимый или занятый путь папки: {path}"
        );
    }
    for path in names.iter().chain(&dirs) {
        for (i, _) in path.match_indices('/') {
            ensure!(
                !names.contains(&path[..i]),
                "Файл вместо папки: {}",
                &path[..i]
            );
        }
    }
    Ok(())
}
// The only executable accepted by GWP: CEF 150.0.26 windows64 bootstrap.exe.
// The host and the SDK must be supplied by the same signed native module.
pub const CEF_BOOTSTRAP: &str = "bin/win64/grailwar_cef.exe";
pub const CEF_BOOTSTRAP_SIZE: u64 = 3_175_424;
pub const CEF_BOOTSTRAP_HASH: &str =
    "3b8960d2dbfa1e8af9d0982a0b3a29ba5b388e4b3f03200ace16e8c189a202fc";
pub fn native_path(path: &str) -> bool {
    if path == CEF_BOOTSTRAP {
        return true;
    }
    if !checked_path(path).is_ok_and(|s| s == path) {
        return false;
    }
    if let Some(name) = path.strip_prefix("garrysmod/lua/bin/") {
        return !name.contains('/') && name.starts_with("gmcl_") && name.ends_with("_win64.dll");
    }
    let Some(name) = path.strip_prefix("bin/win64/") else {
        return false;
    };
    if name.contains('/') {
        return name.starts_with("locales/")
            && name.matches('/').count() == 1
            && name.ends_with(".pak");
    }
    !matches!(
        name,
        "engine.dll"
            | "client.dll"
            | "server.dll"
            | "steam_api64.dll"
            | "steamclient64.dll"
            | "tier0.dll"
            | "vstdlib.dll"
            | "filesystem_stdio.dll"
            | "launcher.dll"
    ) && matches!(
        name.rsplit_once('.').map(|v| v.1),
        Some("dll" | "pak" | "dat" | "bin" | "json" | "ini" | "conf")
    )
}
fn valid_icon(icon: &str) -> bool {
    let Some(value) = icon.strip_prefix("data:image/png;base64,") else {
        return false;
    };
    if icon.len() > 65536 {
        return false;
    }
    let Ok(data) = STANDARD.decode(value) else {
        return false;
    };
    data.len() >= 45
        && data.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")
        && data.ends_with(b"\0\0\0\0IEND\xaeB`\x82")
        && [16, 20]
            .iter()
            .all(|&i| (1..=1024).contains(&u32::from_be_bytes(data[i..i + 4].try_into().unwrap())))
}
impl Module {
    pub fn validate(&self, id: &str, category: &str, files: &[Entry]) -> Result<()> {
        let native = category == "native";
        ensure!(
            self.format_version == 2
                && matches!(category, "native" | "resources")
                && !self.name.trim().is_empty()
                && self.name.len() <= 128
                && self.description.len() <= 4096,
            "Некорректное описание модуля."
        );
        ensure!(
            self.icon.is_empty() || valid_icon(&self.icon),
            "Выберите иконку PNG до 48 КБ и 1024 × 1024 пикселей."
        );
        ensure!(
            self.architecture == "x86_64" || (!native && self.architecture == "any"),
            "Неверная архитектура."
        );
        ensure!(
            (!native || !self.builds.is_empty())
                && self.builds.len() <= 128
                && self.builds.iter().all(|b| valid_build(b)),
            "Укажите совместимые сборки GMod."
        );
        ensure!(
            self.capabilities.len() <= 1 && self.capabilities.iter().all(|s| s == "vulkan14"),
            "Неизвестное требование к системе."
        );
        let mut refs = BTreeSet::new();
        ensure!(
            self.dependencies.len() + self.conflicts.len() <= 128
                && self
                    .dependencies
                    .iter()
                    .chain(&self.conflicts)
                    .all(|s| valid_id(s) && s != id && refs.insert(s)),
            "Некорректные зависимости."
        );
        ensure!(
            self.directories.len() <= 4096
                && files.len() <= 8192
                && files
                    .iter()
                    .try_fold(0u64, |sum, f| sum.checked_add(f.size))
                    .is_some_and(|n| n <= MAX_MODULE_BYTES),
            "Неверный каталог."
        );
        validate_layout(files.iter().map(|f| f.path.as_str()), &self.directories)?;
        let contents: BTreeMap<_, _> = files.iter().map(|f| (&f.path, &f.sha256)).collect();
        if files
            .iter()
            .any(|f| f.path == CEF_BOOTSTRAP || f.path == "bin/win64/grailwar_cef.dll")
        {
            ensure!(
                native
                    && id == "grailwar-cef"
                    && self.required
                    && self.enabled_by_default
                    && !self.originals.contains_key(CEF_BOOTSTRAP)
                    && !self.originals.contains_key("bin/win64/grailwar_cef.dll")
                    && files.iter().any(|f| f.path == CEF_BOOTSTRAP
                        && f.sha256 == CEF_BOOTSTRAP_HASH
                        && f.size == CEF_BOOTSTRAP_SIZE)
                    && [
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
                        "d3dcompiler_47.dll",
                        "dxcompiler.dll",
                        "dxil.dll",
                        "libegl.dll",
                        "libglesv2.dll"
                    ]
                    .iter()
                    .all(|name| contents.contains_key(&format!("bin/win64/{name}"))),
                "Неверная или неполная сборка GrailWar CEF."
            );
        }
        ensure!(
            self.originals
                .iter()
                .all(|(p, h)| native && is_hash(h) && contents.get(p).is_some_and(|v| *v != h)),
            "Неверная контрольная сумма штатной библиотеки."
        );
        for f in files {
            ensure!(
                module_path(&f.path)
                    && (!f.path.ends_with(".vcs") || shader_size(f.size))
                    && (!f.path.ends_with(".json")
                        || (1..=crate::public_config::MAX_BYTES).contains(&f.size))
                    && if native {
                        native_path(&f.path) && f.size > 0
                    } else {
                        asset_allowed(&f.path) && !f.path.ends_with(".lua")
                    },
                "Недопустимый файл {}",
                f.path
            );
        }
        Ok(())
    }
    pub fn compatible(&self, build: &str) -> bool {
        self.builds.is_empty() || self.builds.iter().any(|b| b == build)
    }
}
pub fn valid_build(build: &str) -> bool {
    (1..=16).contains(&build.len()) && build.bytes().all(|c| c.is_ascii_digit())
}
fn module_path(path: &str) -> bool {
    checked_path(path).is_ok_and(|s| s == path)
        && path.split('/').all(|s| {
            !s.starts_with('.') && !s.starts_with("sv_") && s != "server" && !s.ends_with(".lua")
        })
}
impl Package {
    pub fn required(&self) -> bool {
        self.module.as_ref().is_none_or(|x| x.required)
    }
    pub fn native(&self) -> bool {
        self.module.is_some() && self.category == "native"
    }
    pub fn component(&self, f: &Entry) -> Option<ComponentFile> {
        if !self.native() {
            return None;
        }
        Some(ComponentFile {
            target: f.path.clone(),
            asset: Asset {
                sha256: f.sha256.clone(),
                size: f.size,
                urls: vec![],
            },
            original: self.module.as_ref()?.originals.get(&f.path).cloned(),
        })
    }
}
impl Manifest {
    fn enabled_modules<'a>(
        &self,
        prefs: &BTreeMap<String, bool>,
        builds: impl IntoIterator<Item = &'a str> + Clone,
    ) -> Result<BTreeSet<String>> {
        let mut active = BTreeSet::new();
        for p in &self.packages {
            if p.required()
                || prefs
                    .get(&p.id)
                    .copied()
                    .unwrap_or_else(|| p.module.as_ref().is_some_and(|v| v.enabled_by_default))
            {
                active.insert(p.id.clone());
            }
        }
        for p in self.packages.iter().filter(|p| active.contains(&p.id)) {
            ensure!(
                p.dependencies.iter().all(|v| active.contains(v)),
                "Сначала включите зависимости «{}».",
                p.title
            );
            if let Some(m) = &p.module {
                ensure!(
                    m.conflicts.iter().all(|v| !active.contains(v)),
                    "Конфликт модуля «{}».",
                    p.title
                );
                ensure!(
                    builds.clone().into_iter().all(|b| m.compatible(b)),
                    "Модуль «{}» несовместим с этой сборкой игры.",
                    p.title
                );
            }
        }
        Ok(active)
    }

    /// Check all advertised builds without duplicating the full file tables
    /// for each BuildID. Call after validating the complete manifest.
    pub fn validate_default_modules(&self, builds: &[String]) -> Result<()> {
        self.enabled_modules(&BTreeMap::new(), builds.iter().map(String::as_str))?;
        Ok(())
    }

    /// An explicit false may never silently disable a mandatory dependency.
    pub fn select_modules(
        &mut self,
        prefs: &BTreeMap<String, bool>,
        build: Option<&str>,
    ) -> Result<()> {
        let active = self.enabled_modules(prefs, build)?;
        self.packages.retain(|p| active.contains(&p.id));
        self.validate()
    }
}
