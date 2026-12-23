//! The only host entry point is the ordinary x64 GMod module. Keep this crate free of UI and HTTP.
#![allow(clippy::missing_safety_doc)]
use anyhow::{Context, Result, ensure};
use gw_session::{TICKET, Ticket, Trust, VERSION, data_dir, now, unseal};
use gwp::{Envelope, Keys, Secret, Vfs, Zeroizing, digest, safe_join};
use std::{
    cell::RefCell,
    ffi::{CStr, CString, c_char},
    fs::{File, OpenOptions},
    io::Write,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
};
struct Runtime {
    vfs: Vfs,
    pipe: File,
    ticket: Ticket,
    paths: Vec<CString>,
    proof_sent: bool,
    world: bool,
    map: MapState,
}
#[derive(Clone, Copy, PartialEq)]
enum MapState {
    Direct,
    Loading,
    Waiting(u64),
    Requested(u64),
    Released,
}

// Only the game thread reads this pipe. Never block that thread waiting for the UI.
#[cfg(windows)]
fn released(pipe: &mut File) -> Result<bool> {
    use std::{io::Read, os::windows::io::AsRawHandle};
    use windows_sys::Win32::System::Pipes::PeekNamedPipe;
    let mut available = 0;
    let ok = unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            &mut available,
            ptr::null_mut(),
        )
    };
    ensure!(ok != 0, "Лаунчер закрыл подготовку карты.");
    if available == 0 {
        return Ok(false);
    }
    let mut command = [0u8];
    pipe.read_exact(&mut command)?;
    ensure!(command == *b"P", "Неверная команда входа.");
    Ok(true)
}
#[cfg(not(windows))]
fn released(_: &mut File) -> Result<bool> {
    anyhow::bail!("Windows required")
}

impl Runtime {
    fn stage(&mut self, name: &str, pressed: bool) -> Result<i32> {
        if matches!(self.map, MapState::Direct | MapState::Released) {
            return Ok(0);
        }
        let now = now();
        if self.map == MapState::Loading {
            ensure!(
                !name.is_empty() && name.len() <= 128 && !name.contains(['/', '\\']),
                "Некорректная карта."
            );
            let path = format!("maps/{}.bsp", name.to_ascii_lowercase());
            let mut header = [0; 4];
            ensure!(
                self.vfs.read(&path, 0, &mut header)? == 4 && header == *b"VBSP",
                "Карта не найдена в подписанном GWP."
            );
            self.map = MapState::Waiting((now + 120).min(self.ticket.expires.saturating_sub(8)));
            self.pipe.write_all(b"M")?;
        }
        let (MapState::Waiting(until) | MapState::Requested(until)) = self.map else {
            anyhow::bail!("invalid map state")
        };
        ensure!(now < until, "Время ожидания входа истекло.");
        if pressed && matches!(self.map, MapState::Waiting(_)) {
            self.pipe.write_all(b"J")?;
            self.map = MapState::Requested(until);
        }
        if released(&mut self.pipe)? {
            self.map = MapState::Released;
            return Ok(0);
        }
        Ok((until - now) as i32)
    }
    fn load(address: &str) -> Result<Self> {
        Self::mount(address, &data_dir()?, &Trust::load()?)
    }
    fn mount(address: &str, root: &std::path::Path, trust: &Trust) -> Result<Self> {
        let ticket: Ticket =
            unseal(&root.join(TICKET)).context("Запустите игру через GrailWar Launcher.")?;
        ticket.validate()?;
        ensure!(
            ticket.addresses.iter().any(|a| a == address),
            "Адрес не совпадает с допуском."
        );
        let path = safe_join(
            &root.join("releases"),
            &format!("{}.json", ticket.manifest),
            false,
        )?;
        ensure!(
            path.metadata()?.len() <= gwp::MAX_MANIFEST as u64 * 2,
            "manifest too large"
        );
        let raw = std::fs::read(path)?;
        ensure!(digest(&raw) == ticket.manifest, "unexpected manifest");
        let mut keys = Keys {
            signing: trust.keys()?,
            ..Keys::default()
        };
        let m = serde_json::from_slice::<Envelope>(&raw)?.verify(
            &keys.signing,
            &ticket.channel,
            ticket.generation,
        )?;
        ensure!(
            m.runtime == VERSION && m.generation == ticket.generation,
            "Версия Runtime не совпадает с выпуском."
        );
        for key in &ticket.keys {
            keys.add_secret(Secret::new(gwp::key32(key)?))
        }
        let vfs = Vfs::mount(&root.join("objects"), &m, &keys, ticket.cache_mib)?;
        let paths = vfs
            .paths()
            .filter(|p| p.ends_with(".lua"))
            .map(CString::new)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut options = OpenOptions::new();
        options.write(true).read(ticket.preload_map);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.security_qos_flags(0x10000);
        }
        let mut pipe = options
            .open(ticket.pipe_name())
            .context("Нет связи с лаунчером.")?;
        pipe.write_all(b"R")?;
        Ok(Self {
            map: if ticket.preload_map {
                MapState::Loading
            } else {
                MapState::Direct
            },
            vfs,
            pipe,
            ticket,
            paths,
            proof_sent: false,
            world: false,
        })
    }
}
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn start_in(address: &str, root: &std::path::Path, trust: &Trust) -> Result<()> {
    let rt = Runtime::mount(address, root, trust)?;
    ACTIVE.with(|v| *v.borrow_mut() = Some(rt));
    Ok(())
}
impl Drop for Runtime {
    fn drop(&mut self) {
        let _ = self.pipe.write_all(b"X");
    }
}
thread_local! {
    static ACTIVE:RefCell<Option<Runtime>>=const{RefCell::new(None)};
    static ERROR:RefCell<CString>=RefCell::new(CString::default());
}
fn protect<T>(fallback: T, op: impl FnOnce() -> Result<T>) -> T {
    let e = match catch_unwind(AssertUnwindSafe(op)) {
        Ok(Ok(x)) => return x,
        Ok(Err(e)) => format!("{e:#}"),
        Err(_) => "Runtime panic".into(),
    };
    ERROR.with(|v| *v.borrow_mut() = CString::new(e.replace('\0', "?")).unwrap_or_default());
    fallback
}
fn with<T>(fallback: T, op: impl FnOnce(&mut Runtime) -> Result<T>) -> T {
    protect(fallback, || {
        ACTIVE.with(|cell| op(cell.borrow_mut().as_mut().context("Runtime закрыт.")?))
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn gw_runtime_error() -> *const c_char {
    ERROR.with(|s| s.borrow().as_ptr())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gw_runtime_start(addr: *const c_char) -> bool {
    protect(false, || {
        ensure!(!addr.is_null(), "no server");
        let rt = Runtime::load(unsafe { CStr::from_ptr(addr) }.to_str()?)?;
        ACTIVE.with(|v| *v.borrow_mut() = Some(rt));
        Ok(true)
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn gw_runtime_end() {
    ACTIVE.with(|v| {
        v.borrow_mut().take();
    });
}
#[unsafe(no_mangle)]
pub extern "C" fn gw_runtime_path(i: usize) -> *const c_char {
    with(ptr::null(), |rt| {
        Ok(rt.paths.get(i).map_or(ptr::null(), |s| s.as_ptr()))
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gw_runtime_script(path: *const c_char, out: *mut u8, cap: usize) -> i32 {
    with(-1, |rt| {
        ensure!(!path.is_null(), "missing script");
        let name = unsafe { CStr::from_ptr(path) }.to_str()?;
        let normalized = gwp::checked_path(name)?;
        gwp::client_script(&normalized)?;
        let n = rt.vfs.len(&normalized)? as usize;
        ensure!(
            (1..=4 * 1024 * 1024).contains(&n),
            "Lua file too large or empty"
        );
        if !out.is_null() {
            ensure!(cap >= n, "buffer too small");
            let buf = unsafe { std::slice::from_raw_parts_mut(out, n) };
            ensure!(rt.vfs.read(&normalized, 0, buf)? == n, "short read");
        }
        Ok(n as i32)
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gw_runtime_stage(map: *const c_char, pressed: bool) -> i32 {
    with(-1, |rt| {
        ensure!(!map.is_null(), "Карта не определена.");
        rt.stage(unsafe { CStr::from_ptr(map) }.to_str()?, pressed)
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gw_runtime_proof(out: *mut u8, cap: usize) -> bool {
    with(false, |rt| {
        ensure!(
            !out.is_null()
                && !rt.proof_sent
                && rt.ticket.expires > now()
                && matches!(rt.map, MapState::Direct | MapState::Released),
            "Допуск уже выдан или просрочен."
        );
        let t = &rt.ticket;
        let data = Zeroizing::new(serde_json::to_vec(
            &serde_json::json!({"ID":t.id,"Ticket":t.ticket,"Runtime":VERSION,"Generation":t.generation}),
        )?);
        ensure!(data.len() < cap, "buffer too small");
        unsafe {
            ptr::copy_nonoverlapping(data.as_ptr(), out, data.len());
            out.add(data.len()).write(0);
        }
        rt.proof_sent = true;
        Ok(true)
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn gw_runtime_world() -> bool {
    with(false, |rt| {
        ensure!(rt.proof_sent, "Нет подтверждения допуска.");
        if !rt.world {
            rt.pipe.write_all(b"W")?;
            rt.world = true;
        }
        Ok(true)
    })
}
