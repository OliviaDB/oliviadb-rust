// SPDX-License-Identifier: Apache-2.0
//! The functions of `oliviadb_dli.h` this crate calls, resolved when the library is loaded.

use std::ffi::{CStr, OsStr};
use std::os::raw::{c_char, c_int, c_void};

use crate::{Error, Result};

/// `oliviadb_arg`: an argument with its length.
#[repr(C)]
pub(crate) struct Arg {
    pub ptr: *mut c_void,
    pub len: usize,
}

type Sys = *mut c_void;
type Prog = *mut c_void;

pub(crate) struct Api {
    // Keeps the library loaded while any function pointer below can be called.
    _lib: libloading::Library,
    pub abi_version: unsafe extern "C" fn() -> c_int,
    pub last_error: unsafe extern "C" fn() -> *const c_char,
    pub open: unsafe extern "C" fn(*const c_char, c_int) -> Sys,
    pub close: unsafe extern "C" fn(Sys),
    pub define: unsafe extern "C" fn(Sys, *const c_char, usize) -> c_int,
    pub load_library: unsafe extern "C" fn(Sys, *const c_char) -> c_int,
    pub map_database: unsafe extern "C" fn(Sys, *const c_char, *const c_char) -> c_int,
    pub set_dd: unsafe extern "C" fn(Sys, *const c_char, *const c_char) -> c_int,
    pub dataset_write_v: Option<unsafe extern "C" fn(Sys, *const c_char, *const c_void, usize) -> c_int>,
    pub dataset_read_v: Option<unsafe extern "C" fn(Sys, *const c_char, *mut c_void, usize) -> i64>,
    pub schedule: unsafe extern "C" fn(Sys, *const c_char, c_int) -> Prog,
    pub pcb_count: unsafe extern "C" fn(Prog) -> c_int,
    pub pcb_address: unsafe extern "C" fn(Prog, c_int) -> *mut c_void,
    pub mask_len: unsafe extern "C" fn(Prog, c_int) -> usize,
    pub io_size: unsafe extern "C" fn(Prog, c_int) -> usize,
    pub call: unsafe extern "C" fn(Prog, c_int, *const c_void, *mut c_void, usize, *const Arg, c_int) -> c_int,
    pub abend_code: unsafe extern "C" fn(Prog) -> *const c_char,
    pub sync: unsafe extern "C" fn(Prog) -> c_int,
    pub backout: unsafe extern "C" fn(Prog) -> c_int,
    pub terminate: unsafe extern "C" fn(Prog) -> c_int,
    pub abort: unsafe extern "C" fn(Prog),
    /// C ABI 14 (client mode); absent from older libraries.
    pub connect: Option<unsafe extern "C" fn(*const c_char, *const c_char) -> Sys>,
    pub is_remote: Option<unsafe extern "C" fn(Sys) -> c_int>,
    pub outcome: Option<unsafe extern "C" fn(Sys) -> c_int>,
    /// C ABI 15 (OliviaDB's own randomizing module chosen by the host); absent from older libraries.
    pub register_olvhash1: Option<unsafe extern "C" fn(Sys, *const c_char) -> c_int>,
    /// C ABI 16 (a call site's layout); absent from older libraries.
    pub call_layout: Option<unsafe extern "C" fn(Prog, c_int, *const c_char, usize, i32) -> i64>,
}

/// An error and its sources: libloading says only "dlopen failed" and keeps what dlerror(3) or
/// GetLastError() said as the source.
fn reason(e: &dyn std::error::Error) -> String {
    let mut text = e.to_string();
    let mut at = e.source();
    while let Some(cause) = at {
        text = format!("{text}: {cause}");
        at = cause.source();
    }
    text
}

impl Api {
    pub fn load(path: &OsStr) -> Result<Api> {
        let what = path.to_string_lossy().into_owned();
        // Loading runs the library's initialisers: liboliviadb_dli has none beyond Rust's
        // own runtime setup.
        let lib = unsafe { libloading::Library::new(path) }
            .map_err(|e| Error::Load(format!("{what}: {}; set OLIVIADB_DLI_LIB to the library's file", reason(&e))))?;
        macro_rules! sym {
            ($name:literal) => {
                *unsafe { lib.get(concat!($name, "\0").as_bytes()) }.map_err(|e| Error::Load(format!("{what}: no {}: {e}", $name)))?
            };
        }
        Ok(Api {
            abi_version: sym!("oliviadb_abi_version"),
            last_error: sym!("oliviadb_last_error"),
            open: sym!("oliviadb_open"),
            close: sym!("oliviadb_close"),
            define: sym!("oliviadb_define"),
            load_library: sym!("oliviadb_load_library"),
            map_database: sym!("oliviadb_map_database"),
            set_dd: sym!("oliviadb_set_dd"),
            dataset_write_v: unsafe { lib.get(b"oliviadb_dataset_write_v\0") }.ok().map(|f| *f),
            dataset_read_v: unsafe { lib.get(b"oliviadb_dataset_read_v\0") }.ok().map(|f| *f),
            schedule: sym!("oliviadb_schedule"),
            pcb_count: sym!("oliviadb_pcb_count"),
            pcb_address: sym!("oliviadb_pcb_address"),
            mask_len: sym!("oliviadb_mask_len"),
            io_size: sym!("oliviadb_io_size"),
            call: sym!("oliviadb_call"),
            abend_code: sym!("oliviadb_abend_code"),
            sync: sym!("oliviadb_sync"),
            backout: sym!("oliviadb_backout"),
            terminate: sym!("oliviadb_terminate"),
            abort: sym!("oliviadb_abort"),
            connect: unsafe { lib.get(b"oliviadb_connect\0") }.ok().map(|f| *f),
            is_remote: unsafe { lib.get(b"oliviadb_is_remote\0") }.ok().map(|f| *f),
            outcome: unsafe { lib.get(b"oliviadb_outcome\0") }.ok().map(|f| *f),
            register_olvhash1: unsafe { lib.get(b"oliviadb_register_olvhash1\0") }.ok().map(|f| *f),
            call_layout: unsafe { lib.get(b"oliviadb_call_layout\0") }.ok().map(|f| *f),
            _lib: lib,
        })
    }

    /// The library's last error on this thread, as an [`Error::Library`].
    pub fn error(&self, what: &str) -> Error {
        let p = unsafe { (self.last_error)() };
        let m = if p.is_null() { String::new() } else { unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned() };
        Error::Library(if m.is_empty() { what.to_string() } else { format!("{what}: {m}") })
    }
}
