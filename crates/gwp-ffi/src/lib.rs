//! C ABI v1. The caller owns buffers and must supply valid live handles and NUL-terminated strings.
#![allow(clippy::missing_safety_doc)]
use anyhow::{Context, Result, ensure};
use gwp::*;
use std::{
    cell::RefCell,
    ffi::{CStr, CString, c_char},
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    ptr,
};
thread_local! {static ERROR:RefCell<CString>=RefCell::new(CString::default());}
fn call<T>(failed: T, op: impl FnOnce() -> Result<T>) -> T {
    let msg = match catch_unwind(AssertUnwindSafe(op)) {
        Ok(Ok(v)) => return v,
        Ok(Err(e)) => format!("{e:#}"),
        Err(_) => "GWP unexpected panic".to_owned(),
    };
    ERROR.with(|e| *e.borrow_mut() = CString::new(msg.replace('\0', "?")).unwrap_or_default());
    failed
}
unsafe fn string<'a>(p: *const c_char) -> Result<&'a str> {
    ensure!(!p.is_null(), "null string");
    Ok(unsafe { CStr::from_ptr(p) }.to_str()?)
}
unsafe fn keys(k: *const [u8; 32], s: *const [u8; 32]) -> Result<(VerifyingKey, Option<Secret>)> {
    let key = VerifyingKey::from_bytes(unsafe { k.as_ref() }.context("public key required")?)?;
    Ok((key, unsafe { s.as_ref() }.copied().map(Secret::new)))
}
unsafe fn copy(v: &[u8], out: *mut u8, cap: usize) -> Result<i64> {
    if out.is_null() && cap == 0 {
        return Ok(v.len() as i64);
    }
    ensure!(!out.is_null() && cap >= v.len(), "short output buffer");
    unsafe { ptr::copy_nonoverlapping(v.as_ptr(), out, v.len()) };
    Ok(v.len() as i64)
}
#[unsafe(no_mangle)]
pub extern "C" fn gwp_abi() -> u32 {
    1
}
#[unsafe(no_mangle)]
pub extern "C" fn gwp_error() -> *const c_char {
    ERROR.with(|e| e.borrow().as_ptr())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gwp_open(
    file: *const c_char,
    key: *const [u8; 32],
    secret: *const [u8; 32],
) -> *mut Reader {
    call(ptr::null_mut(), || unsafe {
        let (key, s) = keys(key, secret)?;
        Ok(Box::into_raw(Box::new(Reader::open(
            Path::new(string(file)?),
            &key,
            s.as_ref(),
        )?)))
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gwp_verify(r: *const Reader) -> i32 {
    call(-1, || {
        unsafe { r.as_ref() }.context("null handle")?.verify()?;
        Ok(0)
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gwp_index(r: *const Reader, out: *mut u8, cap: usize) -> i64 {
    call(-1, || unsafe {
        copy(
            &serde_json::to_vec(r.as_ref().context("null handle")?.index())?,
            out,
            cap,
        )
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gwp_block(r: *const Reader, i: u32, out: *mut u8, cap: usize) -> i64 {
    call(-1, || unsafe {
        copy(
            &r.as_ref().context("null handle")?.block(i as usize)?,
            out,
            cap,
        )
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gwp_close(r: *mut Reader) {
    if !r.is_null() {
        unsafe { drop(Box::from_raw(r)) }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gwp_mount(
    root: *const c_char,
    manifest: *const c_char,
    channel: *const c_char,
    min: u64,
    key: *const [u8; 32],
    secret: *const [u8; 32],
    cache: u32,
) -> *mut Vfs {
    call(ptr::null_mut(), || unsafe {
        let (key, s) = keys(key, secret)?;
        let mut trust = Keys {
            signing: vec![key],
            ..Keys::default()
        };
        if let Some(s) = s {
            trust.add_secret(s)
        }
        let raw = string(manifest)?;
        ensure!(raw.len() <= MAX_MANIFEST * 2, "manifest too large");
        let m =
            serde_json::from_str::<Envelope>(raw)?.verify(&trust.signing, string(channel)?, min)?;
        Ok(Box::into_raw(Box::new(Vfs::mount(
            Path::new(string(root)?),
            &m,
            &trust,
            cache as usize,
        )?)))
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gwp_length(v: *const Vfs, name: *const c_char) -> i64 {
    call(-1, || unsafe {
        Ok(v.as_ref().context("null mount")?.len(string(name)?)? as i64)
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gwp_read(
    v: *const Vfs,
    name: *const c_char,
    offset: u64,
    out: *mut u8,
    len: usize,
) -> i64 {
    call(-1, || unsafe {
        ensure!(
            !out.is_null() && len <= isize::MAX as usize,
            "invalid output buffer"
        );
        Ok(v.as_ref().context("null mount")?.read(
            string(name)?,
            offset,
            std::slice::from_raw_parts_mut(out, len),
        )? as i64)
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gwp_unmount(v: *mut Vfs) {
    if !v.is_null() {
        unsafe { drop(Box::from_raw(v)) }
    }
}
