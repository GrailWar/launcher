//! A GMod installation is shared by all projects and Windows profiles.
//! Borrow the directory by physical identity, including during recovery.
use crate::{
    engine::DisplayMode,
    steam::{self, Game},
};
use anyhow::{Context, Result, ensure};
use semver::Version;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

pub(crate) fn release_version(value: &str) -> Result<Version> {
    let v = Version::parse(value)?;
    ensure!(
        v.pre.is_empty() && v.build.is_empty() && v.major.max(v.minor).max(v.patch) < 1_000_000,
        "Укажите версию выпуска в формате X.Y.Z."
    );
    Ok(v)
}

/// Shared by local preparation and binding an authenticated v2 assignment.
/// The caller checks the GWP manifest structure and its own trust boundary.
pub fn validate_assignment(manifest: &gwp::Manifest, builds: &[String]) -> Result<()> {
    let minimum = release_version(&manifest.min_launcher)?;
    let runtime = release_version(&manifest.runtime)?;
    ensure!(
        minimum >= Version::new(0, 2, 0)
            && (1..=128).contains(&builds.len())
            && builds.iter().all(|b| gwp::valid_build(b))
            && builds.windows(2).all(|pair| pair[0] < pair[1]),
        "Проверьте версию Launcher и список сборок Garry’s Mod."
    );
    ensure!(
        manifest.components.is_empty()
            && manifest.packages.iter().any(|p| p.native()
                && p.module.as_ref().is_some_and(|v| v.required)
                && p.files
                    .iter()
                    .any(|f| f.path == "garrysmod/lua/bin/gmcl_grailwar_win64.dll")),
        "Проверьте Runtime и состав сборки."
    );
    let ids: BTreeSet<_> = manifest.packages.iter().map(|p| &p.id).collect();
    // Keep in sync with Web Core's fitsGateRequest. Reserve the scalar fields,
    // then count every module ID and every possible native path/hash pair,
    // including optional modules. Path validation excludes JSON delimiters.
    let mut gate_bytes = 1024usize;
    for package in &manifest.packages {
        let module = package
            .module
            .as_ref()
            .context("В выпуске нужен модуль GWP.")?;
        ensure!(
            package.priority == 0 && module.conflicts.iter().all(|id| ids.contains(id)),
            "Проверьте приоритет и связи модуля {}.",
            package.id
        );
        gate_bytes += package.id.len() + 3;
        if !package.native() {
            continue;
        }
        for file in &package.files {
            gate_bytes += file.path.len() + 64 + 6;
        }
        if package.files.iter().any(|f| f.path == gwp::CEF_BOOTSTRAP) {
            ensure!(
                minimum >= Version::new(0, 2, 1) && runtime >= Version::new(0, 1, 1),
                "Для GrailWar CEF нужны Launcher от 0.2.1 и Runtime от 0.1.1."
            );
        }
    }
    ensure!(
        gate_bytes <= 256 << 10,
        "Список нативных файлов слишком велик для допуска. Сократите число файлов или длину путей."
    );
    manifest.validate_default_modules(builds)
}

pub(crate) fn discover(root: &Path, display: DisplayMode) -> Result<Game> {
    let path = root.join("steam.json");
    let hint = match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
        Ok(m) => {
            ensure!(
                m.is_file() && !gwp::link(&m) && m.len() < 16384,
                "Проверьте каталог Steam."
            );
            Some(serde_json::from_slice::<PathBuf>(&fs::read(path)?)?)
        }
    };
    let mut game = steam::discover(hint.as_deref())?;
    game.display = display;
    Ok(game)
}

#[derive(Debug)]
pub(crate) struct LibraryLock {
    id: String,
    // On Windows omit FILE_SHARE_DELETE so the borrowed directory cannot
    // be moved out from under an active transaction.
    _directory: fs::File,
    #[cfg(windows)]
    _guard: std::os::windows::io::OwnedHandle,
}

fn directory(path: &Path) -> Result<(fs::File, String)> {
    let meta = path.symlink_metadata()?;
    ensure!(
        path.is_absolute() && meta.is_dir() && !gwp::link(&meta),
        "Проверьте папку игры в Steam."
    );
    let real = path.canonicalize()?;
    #[cfg(windows)]
    {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle,
        };
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(real)?;
        let meta = file.metadata()?;
        ensure!(
            meta.is_dir() && !gwp::link(&meta),
            "Каталог игры изменился."
        );
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the live directory handle and the output buffer are owned locally.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let id = format!(
            "{:08x}.{:08x}{:08x}",
            info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow
        );
        Ok((file, id))
    }
    #[cfg(not(windows))]
    {
        let f = fs::File::open(&real)?;
        Ok((f, real.to_string_lossy().into_owned()))
    }
}

impl LibraryLock {
    pub(crate) fn acquire(path: &Path) -> Result<Self> {
        let (_directory, id) = directory(path)?;
        #[cfg(windows)]
        let _guard = {
            use std::os::windows::io::{FromRawHandle, OwnedHandle};
            use windows_sys::Win32::{
                Foundation::{ERROR_ALREADY_EXISTS, GetLastError},
                System::Threading::CreateMutexW,
            };
            let name = format!("Global\\GrailWar.GMod.{id}\0")
                .encode_utf16()
                .collect::<Vec<_>>();
            // Existence of the kernel object is the lease. No thread owns
            // the mutex; futures may move between workers. A crash closes
            // the final handle, including in another interactive session.
            // SAFETY: the UTF-16 name is terminated and the new handle is
            // immediately wrapped in its sole RAII owner.
            let (handle, err) = unsafe {
                let raw = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
                let error = GetLastError();
                if raw.is_null() {
                    return Err(std::io::Error::from_raw_os_error(error as i32))
                        .context("Нет доступа к блокировке библиотеки Steam.");
                }
                (OwnedHandle::from_raw_handle(raw), error)
            };
            ensure!(
                err != ERROR_ALREADY_EXISTS,
                "Эта библиотека Steam занята другим запуском GrailWar."
            );
            handle
        };
        #[cfg(not(windows))]
        fs2::FileExt::try_lock_exclusive(&_directory).context("Библиотека Steam занята.")?;
        Ok(Self {
            id,
            _directory,
            #[cfg(windows)]
            _guard,
        })
    }
    pub(crate) fn owns(&self, path: &Path) -> Result<bool> {
        Ok(directory(path)?.1 == self.id)
    }
    pub(crate) fn validate(&self, path: &Path) -> Result<()> {
        ensure!(
            self.owns(path)?,
            "Изменилась библиотека Steam. Повторите запуск."
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests;
