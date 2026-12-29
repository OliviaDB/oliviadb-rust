// SPDX-License-Identifier: Apache-2.0
//! OliviaDB inside your own process (cargo feature `embedded`): no server, no socket. The engine
//! is the library `liboliviadb_embedded_ffi` of the release archives, loaded at run time from the
//! file `OLIVIADB_EMBEDDED_LIB` names, else by its platform name from the system's library search
//! path. An [`EmbeddedClient`] opens the model as a server connection does:
//!
//! ```no_run
//! use oliviadb::embedded::Embedded;
//! use oliviadb::model::EntityDb;
//! # fn demo(schema: &oliviadb::schema::Schema) -> Result<(), Box<dyn std::error::Error>> {
//! let store = Embedded::open(&schema.olv()?)?; // temporary: removed when it is closed
//! let db = EntityDb::open(store.client("acme", "app"), schema)?; // principal: the profile's service
//! # Ok(()) }
//! ```
//!
//! [`Embedded::open_at`] keeps the data in a directory. Idempotency keys and transaction handles
//! work as on a server; change streams and the native protocol are for a server.

use std::ffi::{c_void, OsStr};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use crate::dsl::Conn;
use crate::typed::Transport;
use crate::{Error, Result};

/// The C ABI this module calls (`open_at`, `shutdown`, backup and restore are of version 2).
const ABI_VERSION: u32 = 2;

type Out = *mut *mut u8;
type Request = unsafe extern "C" fn(
    *mut c_void,
    *const u8,
    usize,
    *const u8,
    usize,
    *const u8,
    usize,
    *const u8,
    usize,
    *const u8,
    usize,
    *mut u16,
    Out,
    *mut usize,
) -> i32;

struct Api {
    open: unsafe extern "C" fn(*const u8, usize, Out, *mut usize) -> *mut c_void,
    open_at: unsafe extern "C" fn(*const u8, usize, *const u8, usize, u32, u32, Out, *mut usize) -> *mut c_void,
    shutdown: unsafe extern "C" fn(*mut c_void, Out, *mut usize) -> i32,
    close: unsafe extern "C" fn(*mut c_void),
    request: Request,
    admin_request: Request,
    backup: unsafe extern "C" fn(*mut c_void, *const u8, usize, Out, *mut usize) -> i32,
    restore: unsafe extern "C" fn(*const u8, usize, *const u8, usize, Out, *mut usize) -> i32,
    release_history: unsafe extern "C" fn(*mut c_void, Out, *mut usize) -> i32,
    free: unsafe extern "C" fn(*mut u8, usize),
    /// Never dropped: the engine registers an exit handler and runs threads of its own.
    _lib: libloading::Library,
}

fn library_file_name() -> String {
    format!("{}oliviadb_embedded_ffi{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX)
}

fn load(path: &OsStr) -> Result<Api> {
    let what = path.to_string_lossy().into_owned();
    let failed = |e: &dyn std::error::Error| {
        let mut text = format!("{what}: {e}");
        let mut at = e.source();
        while let Some(cause) = at {
            text = format!("{text}: {cause}");
            at = cause.source();
        }
        Error::Config(format!("{text}; set OLIVIADB_EMBEDDED_LIB to the embedded library's file"))
    };
    // SAFETY: loading runs the library's initialisers, those of Rust's runtime only.
    let lib = unsafe { libloading::Library::new(path) }.map_err(|e| failed(&e))?;
    macro_rules! sym {
        ($name:literal) => {
            // SAFETY: the signature is that of the library's header for this ABI version.
            *unsafe { lib.get(concat!($name, "\0").as_bytes()) }.map_err(|e| failed(&e))?
        };
    }
    let version: unsafe extern "C" fn() -> u32 = sym!("oliviadb_embedded_abi_version");
    // SAFETY: no arguments.
    let version = unsafe { version() };
    if version < ABI_VERSION {
        return Err(Error::Config(format!("{what}: C ABI version {version}; this crate needs {ABI_VERSION} (OliviaDB 0.7.1 or later)")));
    }
    Ok(Api {
        open: sym!("oliviadb_embedded_open"),
        open_at: sym!("oliviadb_embedded_open_at"),
        shutdown: sym!("oliviadb_embedded_shutdown"),
        close: sym!("oliviadb_embedded_close"),
        request: sym!("oliviadb_embedded_request"),
        admin_request: sym!("oliviadb_embedded_admin_request"),
        backup: sym!("oliviadb_embedded_backup"),
        restore: sym!("oliviadb_embedded_restore"),
        release_history: sym!("oliviadb_embedded_release_history"),
        free: sym!("oliviadb_embedded_free"),
        _lib: lib,
    })
}

fn api() -> Result<&'static Api> {
    static API: OnceLock<Api> = OnceLock::new();
    if let Some(api) = API.get() {
        return Ok(api);
    }
    let loaded = match std::env::var_os("OLIVIADB_EMBEDDED_LIB") {
        Some(p) if !p.is_empty() => load(&p)?,
        _ => load(OsStr::new(&library_file_name()))?,
    };
    Ok(API.get_or_init(|| loaded))
}

/// The bytes of a buffer the library returned, which is freed.
fn take(api: &Api, p: *mut u8, len: usize) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: the library returned `len` bytes at `p`, freed once here.
    unsafe {
        let text = String::from_utf8_lossy(std::slice::from_raw_parts(p, len)).into_owned();
        (api.free)(p, len);
        text
    }
}

fn utf8(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| Error::Config(format!("{}: the path is not UTF-8", path.display())))
}

/// How [`Embedded::open_at`] treats the directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The directory is missing or empty.
    Create,
    /// The directory holds a database.
    Open,
    /// Either.
    OpenOrCreate,
}

/// When a commit is on disk.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Durability {
    /// Before the commit is acknowledged.
    #[default]
    Synced,
    /// No sync: a crash of the system or a power failure may lose data and may leave a database
    /// that does not open.
    NoSync,
}

struct Store {
    api: &'static Api,
    handle: *mut c_void,
    closed: AtomicBool,
}

// SAFETY: the library's header: a handle may be used by several threads.
unsafe impl Send for Store {}
// SAFETY: as above.
unsafe impl Sync for Store {}

impl Store {
    fn close(&self) -> Result<()> {
        if self.closed.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        let (mut err, mut len) = (null_mut(), 0);
        // SAFETY: the handle lives as long as `self`.
        let rc = unsafe { (self.api.shutdown)(self.handle, &mut err, &mut len) };
        let message = take(self.api, err, len);
        if rc == 0 {
            Ok(())
        } else {
            Err(Error::Config(message))
        }
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        // SAFETY: the last owner: no call is in progress and none can start.
        unsafe { (self.api.close)(self.handle) }
    }
}

/// An open embedded database. Dropping it closes it; its clients then fail with
/// [`Error::Closed`]. One handle serves any number of threads.
pub struct Embedded {
    store: Arc<Store>,
}

impl std::fmt::Debug for Embedded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Embedded").field("closed", &self.store.closed.load(Ordering::SeqCst)).finish()
    }
}

impl Embedded {
    fn new(api: &'static Api, handle: *mut c_void, err: *mut u8, len: usize) -> Result<Embedded> {
        if handle.is_null() {
            return Err(Error::Config(take(api, err, len)));
        }
        Ok(Embedded { store: Arc::new(Store { api, handle, closed: AtomicBool::new(false) }) })
    }

    /// A temporary database for the schema source (`Schema::olv`), removed when it is closed.
    pub fn open(schema: &str) -> Result<Embedded> {
        let api = api()?;
        let (mut err, mut len) = (null_mut(), 0);
        // SAFETY: the schema is valid for its length; the out parameters are writable.
        let handle = unsafe { (api.open)(schema.as_ptr(), schema.len(), &mut err, &mut len) };
        Embedded::new(api, handle, err, len)
    }

    /// The database in the directory `dir`, which holds the data of an `oliviadb-server` of the
    /// same version. A refusal changes nothing.
    pub fn open_at(dir: impl AsRef<Path>, schema: &str, mode: Mode, durability: Durability) -> Result<Embedded> {
        let api = api()?;
        let dir = utf8(dir.as_ref())?;
        let mode = match mode {
            Mode::Create => 0,
            Mode::Open => 1,
            Mode::OpenOrCreate => 2,
        };
        let (mut err, mut len) = (null_mut(), 0);
        // SAFETY: both strings are valid for their lengths; the out parameters are writable.
        let handle = unsafe { (api.open_at)(dir.as_ptr(), dir.len(), schema.as_ptr(), schema.len(), mode, durability as u32, &mut err, &mut len) };
        Embedded::new(api, handle, err, len)
    }

    /// Requests as `principal` of `tenant`: give it to `EntityDb::open` or `v2::Db`.
    pub fn client(&self, tenant: &str, principal: &str) -> EmbeddedClient {
        EmbeddedClient { store: self.store.clone(), tenant: tenant.into(), principal: principal.into(), admin: false }
    }

    /// [`Embedded::client`] with the admin scope (erasure, confirmations, operator reports).
    pub fn admin_client(&self, tenant: &str, principal: &str) -> EmbeddedClient {
        EmbeddedClient { admin: true, ..self.client(tenant, principal) }
    }

    /// Copies the open database to the directory `out`, which must not exist.
    pub fn backup(&self, out: impl AsRef<Path>) -> Result<()> {
        let out = utf8(out.as_ref())?;
        if self.store.closed.load(Ordering::SeqCst) {
            return Err(Error::Closed);
        }
        let api = self.store.api;
        let (mut err, mut len) = (null_mut(), 0);
        // SAFETY: a live handle; the path is valid for its length.
        let rc = unsafe { (api.backup)(self.store.handle, out.as_ptr(), out.len(), &mut err, &mut len) };
        let message = take(api, err, len);
        if rc == 0 {
            Ok(())
        } else {
            Err(Error::Config(message))
        }
    }

    /// A new data directory `dir` from the backup in `backup`.
    pub fn restore_backup(backup: impl AsRef<Path>, dir: impl AsRef<Path>) -> Result<()> {
        let api = api()?;
        let (backup, dir) = (utf8(backup.as_ref())?, utf8(dir.as_ref())?);
        let (mut err, mut len) = (null_mut(), 0);
        // SAFETY: both strings are valid for their lengths.
        let rc = unsafe { (api.restore)(backup.as_ptr(), backup.len(), dir.as_ptr(), dir.len(), &mut err, &mut len) };
        let message = take(api, err, len);
        if rc == 0 {
            Ok(())
        } else {
            Err(Error::Config(message))
        }
    }

    /// Releases old history now: `None` when it was released, else why nothing may be yet.
    pub fn release_history(&self) -> Result<Option<String>> {
        if self.store.closed.load(Ordering::SeqCst) {
            return Err(Error::Closed);
        }
        let api = self.store.api;
        let (mut out, mut len) = (null_mut(), 0);
        // SAFETY: a live handle; the out parameters are writable.
        let rc = unsafe { (api.release_history)(self.store.handle, &mut out, &mut len) };
        let message = take(api, out, len);
        match rc {
            0 => Ok(None),
            1 => Ok(Some(message)),
            _ => Err(Error::Config(message)),
        }
    }

    /// Waits for the calls in progress and closes the database; later calls of its clients fail.
    pub fn close(self) -> Result<()> {
        self.store.close()
    }
}

impl Drop for Embedded {
    fn drop(&mut self) {
        // `close` reports the error; a drop has nowhere to.
        let _ = self.store.close();
    }
}

/// A principal's requests to an [`Embedded`] database; cheap to clone.
#[derive(Clone)]
pub struct EmbeddedClient {
    store: Arc<Store>,
    tenant: Box<str>,
    principal: Box<str>,
    admin: bool,
}

impl std::fmt::Debug for EmbeddedClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmbeddedClient").field("tenant", &self.tenant).field("principal", &self.principal).finish()
    }
}

impl Transport for EmbeddedClient {
    fn send(&self, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        if self.store.closed.load(Ordering::SeqCst) {
            return Err(Error::Closed);
        }
        let api = self.store.api;
        let call = if self.admin { api.admin_request } else { api.request };
        let (body_ptr, body_len) = body.map_or((null(), 0), |b| (b.as_ptr(), b.len()));
        let (mut status, mut out, mut len) = (0u16, null_mut(), 0);
        // SAFETY: a live handle; every string is valid for its length; the out parameters are
        // writable. A call after a concurrent close is answered with an error by the library.
        let rc = unsafe {
            call(
                self.store.handle,
                self.tenant.as_ptr(),
                self.tenant.len(),
                self.principal.as_ptr(),
                self.principal.len(),
                method.as_ptr(),
                method.len(),
                path.as_ptr(),
                path.len(),
                body_ptr,
                body_len,
                &mut status,
                &mut out,
                &mut len,
            )
        };
        let answer = take(api, out, len);
        if rc == 0 {
            Ok((status, answer))
        } else {
            Err(Error::Config(answer))
        }
    }

    // A call in process has no headers: the server takes both as parameters of the path too.
    fn send_keyed(&self, method: &str, path: &str, body: Option<&str>, key: &str) -> Result<(u16, String)> {
        self.send(method, &with_parameter(path, "idempotency-key", key), body)
    }

    fn send_handled(&self, method: &str, path: &str, body: Option<&str>, txn_id: &str) -> Result<(u16, String)> {
        self.send(method, &with_parameter(path, "txn-id", txn_id), body)
    }
}

/// `path` with `name=value` in its query, the value percent-encoded; spaces and tabs around it go, as
/// around the value of a header.
fn with_parameter(path: &str, name: &str, value: &str) -> String {
    use std::fmt::Write as _;
    let mut out = format!("{path}{}{name}=", if path.contains('?') { '&' } else { '?' });
    for b in value.trim_matches([' ', '\t']).bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            // Writing to a String does not fail.
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

impl From<EmbeddedClient> for Conn {
    fn from(c: EmbeddedClient) -> Conn {
        Conn::Http(Box::new(c))
    }
}
