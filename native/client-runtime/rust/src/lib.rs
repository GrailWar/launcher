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
}
impl Runtime {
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
        options.write(true);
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
pub unsafe extern "C" fn gw_runtime_proof(out: *mut u8, cap: usize) -> bool {
    with(false, |rt| {
        ensure!(
            !out.is_null() && !rt.proof_sent && rt.ticket.expires > now(),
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
