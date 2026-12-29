// SPDX-License-Identifier: Apache-2.0
//! DL/I calls from Rust on OliviaDB's DL/I library.
//!
//! This crate binds the C ABI of `liboliviadb_dli` (header `oliviadb_dli.h` of the OliviaDB
//! core, docs.olivia-db.com "DL/I quick start"): it opens a store, imports DBDGEN and PSBGEN
//! source, schedules a program on a PSB and makes the program's DL/I calls with their I/O
//! areas and segment search arguments, as an IMS program does through its PCBs.
//!
//! The library itself is not part of this crate: it is loaded at run time ([`Library::load`])
//! from the file `OLIVIADB_DLI_LIB` names, else by its platform name (`liboliviadb_dli.so`,
//! `liboliviadb_dli.dylib`, `oliviadb_dli.dll`) from the system's library search path. It
//! comes with the OliviaDB release archives; the library and this crate are both Apache-2.0.
//!
//! ```no_run
//! use oliviadb_dli::{Library, Runtime, Ssa};
//! # fn main() -> oliviadb_dli::Result<()> {
//! let lib = Library::load()?;
//! let sys = lib.open("./store", true)?;
//! sys.load_library("./dli")?; // PARTDB.dbd, PARTPSB.psb
//! let mut prog = sys.schedule("PARTPSB", Runtime::AsciiBigEndian)?;
//! let mut io = vec![b' '; prog.io_size(1)];
//! let ssa = Ssa::new("PART").qual("PARTNO", "=", b"P001").build()?;
//! let status = prog.call(1, "GU", &mut io, &[&ssa])?;
//! if status.is_blank() {
//!     println!("{}", String::from_utf8_lossy(&io));
//! }
//! prog.terminate()?;
//! # Ok(()) }
//! ```
//!
//! # Threads
//!
//! A [`System`] is `Send + Sync`: open one per store (or one per DL/I server connection) and
//! share it; it serves several scheduled programs from several threads, each call holding the
//! system's lock for its duration (`oliviadb_dli.h`, "Online use"). A [`Program`] is `Send` but
//! not `Sync`, and its calls take `&mut self`: one thread uses it at a time, as one IMS region
//! runs one program. Schedule one program per thread or per unit of work, never share one. A
//! call that needs a lock another program holds returns [`Error::LockWait`] at once (nothing
//! was done): make it again. In client mode a lost connection is [`Error::Lost`]; the system
//! connects again and [`System::outcome`] tells whether the last commit point committed.

#![deny(missing_docs)]

mod ffi;
mod pcb;
mod ssa;

use std::ffi::{CStr, CString};
use std::fmt;
use std::marker::PhantomData;
use std::os::raw::{c_int, c_void};
use std::path::Path;
use std::sync::Arc;

pub use pcb::Pcb;
pub use ssa::Ssa;

/// The lowest C ABI version of `liboliviadb_dli` this crate works with: 13, the version of
/// OliviaDB 0.1.0 (`oliviadb_abi_version`).
pub const MIN_ABI_VERSION: i32 = 13;

/// An error of this crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The library could not be loaded, or is older than [`MIN_ABI_VERSION`].
    Load(String),
    /// A call of the library failed: its `oliviadb_last_error` text. A DL/I call returns this
    /// when the call could not be attributed to the program or PCB (return value -1).
    Library(String),
    /// The DL/I call ended the program abnormally (return value -2): the abend code
    /// (`U0778` after ROLL, `U0777` for a deadlock victim). The unit of work was backed out;
    /// end the program with [`Program::abort`].
    Abend(String),
    /// The call needs a lock another program holds (return value -3). Nothing was done;
    /// make the call again later.
    LockWait,
    /// An argument this crate cannot pass (a name with a NUL byte, an SSA it cannot build).
    Argument(String),
    /// Client mode (C ABI 14): the connection to the DL/I server ended during the call
    /// (return value -5). The unit of work since the last commit point is backed out in the
    /// server; after a commit point, [`System::outcome`] says whether it committed.
    Lost(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Load(m) => write!(f, "liboliviadb_dli: {m}"),
            Error::Library(m) => write!(f, "liboliviadb_dli: {m}"),
            Error::Abend(c) => write!(f, "the program ended abnormally: {c}"),
            Error::LockWait => write!(f, "the call waits for a lock another program holds"),
            Error::Argument(m) => write!(f, "{m}"),
            Error::Lost(m) => write!(f, "the connection to the DL/I server ended: {m}"),
        }
    }
}

impl std::error::Error for Error {}

/// What the refusals of [`Error::Library`] say, told from the text the engine and a DL/I server
/// write (OliviaDB/oliviadb#1053). No variants: the enum stays as it is.
impl Error {
    fn library_text(&self) -> Option<&str> {
        match self {
            Error::Library(m) => Some(m),
            _ => None,
        }
    }

    /// The store's directory is damaged or incomplete, and nothing was changed: do not try again,
    /// restore the store.
    pub fn is_store_damaged(&self) -> bool {
        self.library_text().is_some_and(|m| m.contains("corruption: "))
    }

    /// The directory or file of a damaged store that the text names.
    pub fn damaged_path(&self) -> Option<&str> {
        let (_, rest) = self.library_text()?.split_once("corruption: ")?;
        let (path, _) = rest.split_once(": ")?;
        path.contains(['/', '\\']).then_some(path)
    }

    /// The HTTP status a DL/I server refused with (client mode).
    pub fn http_status(&self) -> Option<u16> {
        let (_, status) = self.library_text()?.strip_suffix(')')?.rsplit_once(" (")?;
        status.parse().ok().filter(|s| (400..600).contains(s))
    }

    /// The scope a DL/I server says the key or token lacks (403): `oliviadb.read` or
    /// `oliviadb.write`.
    pub fn missing_scope(&self) -> Option<&str> {
        if self.http_status() != Some(403) {
            return None;
        }
        let m = self.library_text()?;
        let scope = &m[m.find("(oliviadb.")? + 1..];
        scope.split_once(')').map(|(s, _)| s)
    }
}

/// Result of this crate.
pub type Result<T> = std::result::Result<T, Error>;

/// How the program's storage represents characters and binary numbers (the `runtime`
/// argument of `oliviadb_schedule`). Segment data, keys and SSA values are the program's
/// bytes; names and function codes in SSAs and calls are in the program's character set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Runtime {
    /// EBCDIC (code page 037), big-endian binary: byte for byte as on the source system.
    Ebcdic,
    /// ASCII, big-endian binary.
    AsciiBigEndian,
    /// ASCII, little-endian binary.
    AsciiLittleEndian,
}

impl Runtime {
    fn code(self) -> c_int {
        match self {
            Runtime::Ebcdic => 0,
            Runtime::AsciiBigEndian => 1,
            Runtime::AsciiLittleEndian => 2,
        }
    }

    fn big_endian(self) -> bool {
        !matches!(self, Runtime::AsciiLittleEndian)
    }
}

/// The status code of a DL/I call: two blanks when the call succeeded, otherwise two
/// characters (`GE`, `GB`, `II`, ...; Application Programming, "Specifying the DB PCB mask",
/// Table 35 note 3). The library returns them in ISO-8859-1 whatever the program's
/// character set.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Status([u8; 2]);

impl Status {
    /// The blank status of a successful call.
    pub const BLANK: Status = Status(*b"  ");

    fn from_rc(rc: c_int) -> Status {
        if rc == 0 {
            Status::BLANK
        } else {
            Status([(rc >> 8) as u8, rc as u8])
        }
    }

    /// Whether the call succeeded (two blanks).
    pub fn is_blank(self) -> bool {
        self == Status::BLANK
    }

    /// The two characters.
    pub fn code(self) -> [u8; 2] {
        self.0
    }

    /// The two characters as text (ISO-8859-1).
    pub fn as_string(self) -> String {
        self.0.iter().map(|&b| b as char).collect()
    }
}

impl PartialEq<&str> for Status {
    fn eq(&self, other: &&str) -> bool {
        other.as_bytes() == self.0
    }
}

impl fmt::Debug for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Status({:?})", self.as_string())
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.as_string())
    }
}

/// The loaded `liboliviadb_dli`. Cheap to clone.
#[derive(Clone)]
pub struct Library {
    api: Arc<ffi::Api>,
}

impl fmt::Debug for Library {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Library").field("abi_version", &self.abi_version()).finish()
    }
}

/// The library's file name on this platform.
pub fn library_file_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "oliviadb_dli.dll"
    } else if cfg!(target_vendor = "apple") {
        "liboliviadb_dli.dylib"
    } else {
        "liboliviadb_dli.so"
    }
}

impl Library {
    /// Load the library from the file `OLIVIADB_DLI_LIB` names, else by
    /// [`library_file_name`] through the system's library search path.
    pub fn load() -> Result<Library> {
        match std::env::var_os("OLIVIADB_DLI_LIB") {
            Some(p) if !p.is_empty() => Library::load_from(p),
            _ => Library::load_from(library_file_name()),
        }
    }

    /// Load the library from a file (a bare file name is searched as the system loader
    /// searches).
    pub fn load_from(path: impl AsRef<std::ffi::OsStr>) -> Result<Library> {
        let api = ffi::Api::load(path.as_ref())?;
        let v = unsafe { (api.abi_version)() };
        if v < MIN_ABI_VERSION {
            return Err(Error::Load(format!("{} has C ABI version {v}; this crate needs {MIN_ABI_VERSION} or later", path.as_ref().to_string_lossy())));
        }
        Ok(Library { api: Arc::new(api) })
    }

    /// The library's C ABI version (`oliviadb_abi_version`).
    pub fn abi_version(&self) -> i32 {
        unsafe { (self.api.abi_version)() }
    }

    /// Open (or create) the databases stored in directory `dir`; `sync`: every commit is
    /// durable when it returns. With `OLIVIADB_DLI_SERVER` set the system is bound to that
    /// DL/I server instead (client mode, C ABI 14; [`Library::connect`]).
    pub fn open(&self, dir: impl AsRef<Path>, sync: bool) -> Result<System> {
        let d = cstr_path(dir.as_ref())?;
        let ptr = unsafe { (self.api.open)(d.as_ptr(), sync as c_int) };
        if ptr.is_null() {
            return Err(self.api.error("open"));
        }
        Ok(System { api: self.api.clone(), ptr })
    }
}

/// Settings of a DL/I server for [`Library::connect`] (spec/dli-programs.md, section 2).
#[derive(Debug, Clone, Default)]
pub struct ConnectOptions {
    /// API key sent to the DL/I server.
    pub key: Option<String>,
    /// Path to a file holding the API key sent to the DL/I server.
    pub key_file: Option<String>,
    /// Path to a PEM CA file trusted instead of the platform's roots.
    pub ca_file: Option<String>,
    /// Expected TLS server hostname for certificate verification.
    pub server_name: Option<String>,
    /// The store, when the server serves several.
    pub store: Option<String>,
}

impl ConnectOptions {
    fn json(&self) -> String {
        let q = |s: &str| {
            let mut o = String::from("\"");
            for c in s.chars() {
                match c {
                    '"' => o.push_str("\\\""),
                    '\\' => o.push_str("\\\\"),
                    c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
                    c => o.push(c),
                }
            }
            o.push('"');
            o
        };
        let items: Vec<String> =
            [("key", &self.key), ("key_file", &self.key_file), ("ca_file", &self.ca_file), ("server_name", &self.server_name), ("store", &self.store)]
                .iter()
                .filter_map(|(k, v)| v.as_ref().map(|v| format!("{}: {}", q(k), q(v))))
                .collect();
        format!("{{{}}}", items.join(", "))
    }
}

impl Library {
    /// A system bound to the DL/I server at `address` (`host:port`, the native protocol
    /// over TLS; or `unix:/path`): its programs' calls run in the server (client mode, C ABI
    /// 14, `oliviadb_connect`).
    pub fn connect(&self, address: &str, options: &ConnectOptions) -> Result<System> {
        let Some(f) = self.api.connect else {
            return Err(Error::Load(format!("the library has C ABI version {}; client mode needs 14", self.abi_version())));
        };
        let a = cstr(address)?;
        let o = cstr(&options.json())?;
        let ptr = unsafe { f(a.as_ptr(), o.as_ptr()) };
        if ptr.is_null() {
            return Err(self.api.error(&format!("connect {address}")));
        }
        Ok(System { api: self.api.clone(), ptr })
    }
}

/// The databases of one store directory with their DBD and PSB definitions
/// (`oliviadb_system`). One system serves programs on several threads.
pub struct System {
    api: Arc<ffi::Api>,
    ptr: *mut c_void,
}

// The C ABI lets one system serve several programs from several threads: each call holds
// the system's lock for its duration ("Online use (ABI version 3)" in oliviadb_dli.h).
unsafe impl Send for System {}
unsafe impl Sync for System {}

impl fmt::Debug for System {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("System").finish_non_exhaustive()
    }
}

impl System {
    fn check(&self, rc: c_int, what: &str) -> Result<()> {
        if rc == 0 {
            Ok(())
        } else {
            Err(self.api.error(what))
        }
    }

    /// Import DBDGEN or PSBGEN source text (the kind is told by its statements).
    pub fn define(&self, source: &str) -> Result<()> {
        let rc = unsafe { (self.api.define)(self.ptr, source.as_ptr().cast(), source.len()) };
        self.check(rc, "define")
    }

    /// Import every `*.dbd` and `*.psb` file of a directory.
    pub fn load_library(&self, dir: impl AsRef<Path>) -> Result<()> {
        let d = cstr_path(dir.as_ref())?;
        let rc = unsafe { (self.api.load_library)(self.ptr, d.as_ptr()) };
        self.check(rc, "load library")
    }

    /// Keep database `dbd` (and its secondary indexes) in the store at `path`, before the
    /// database's first use.
    pub fn map_database(&self, dbd: &str, path: impl AsRef<Path>) -> Result<()> {
        let n = cstr(dbd)?;
        let p = cstr_path(path.as_ref())?;
        let rc = unsafe { (self.api.map_database)(self.ptr, n.as_ptr(), p.as_ptr()) };
        self.check(rc, "map database")
    }

    /// The data set of a GSAM or HSAM DD name for programs scheduled afterwards; `None`
    /// makes the DD a dummy.
    ///
    /// The `Path` is **not a file**: its text is taken as the name of a data set in the store
    /// (a file path names a data set that holds nothing). Prefer [`System::set_dd_dataset`].
    pub fn set_dd(&self, dd: &str, dataset: Option<&Path>) -> Result<()> {
        let p = dataset.map(|p| p.to_str().ok_or_else(|| Error::Argument(format!("{} is not UTF-8", p.display())))).transpose()?;
        self.set_dd_dataset(dd, p)
    }

    /// The data set of the store a GSAM or HSAM DD name refers to for programs scheduled
    /// afterwards; `None` makes the DD a dummy. A DD never set refers to the data set of its
    /// own name. Not in client mode.
    pub fn set_dd_dataset(&self, dd: &str, dataset: Option<&str>) -> Result<()> {
        let n = cstr(dd)?;
        let d = dataset.map(cstr).transpose()?;
        let rc = unsafe { (self.api.set_dd)(self.ptr, n.as_ptr(), d.as_ref().map_or(std::ptr::null(), |d| d.as_ptr())) };
        self.check(rc, "set DD")
    }

    /// Replace a data set of the store (a GSAM or HSAM input) with these records, each with
    /// its own length. Give a fixed-length GSAM database records of its `RECORD=` length. Not
    /// in client mode.
    pub fn write_dataset<R: AsRef<[u8]>>(&self, name: &str, records: &[R]) -> Result<()> {
        let Some(f) = self.api.dataset_write_v else {
            return Err(Error::Load("the library has no oliviadb_dataset_write_v".into()));
        };
        // Each record behind its record descriptor word: the length including it, then two
        // zero bytes.
        let mut data = Vec::new();
        for r in records {
            let r = r.as_ref();
            let n = u16::try_from(r.len() + 4).map_err(|_| Error::Argument(format!("a record of {} bytes is too long", r.len())))?;
            data.extend_from_slice(&n.to_be_bytes());
            data.extend_from_slice(&[0, 0]);
            data.extend_from_slice(r);
        }
        let n = cstr(name)?;
        let rc = unsafe { f(self.ptr, n.as_ptr(), data.as_ptr().cast(), data.len()) };
        self.check(rc, &format!("write data set {name}"))
    }

    /// The records of a data set of the store (a GSAM output), in order. Not in client mode.
    pub fn read_dataset(&self, name: &str) -> Result<Vec<Vec<u8>>> {
        let Some(f) = self.api.dataset_read_v else {
            return Err(Error::Load("the library has no oliviadb_dataset_read_v".into()));
        };
        let n = cstr(name)?;
        let mut buf: Vec<u8> = Vec::new();
        // The data set can grow between two calls: ask again until it fits.
        let need = loop {
            let need = unsafe { f(self.ptr, n.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
            let need = usize::try_from(need).map_err(|_| self.api.error(&format!("read data set {name}")))?;
            if need <= buf.len() {
                break need;
            }
            buf.resize(need, 0);
        };
        let mut records = Vec::new();
        let mut at = 0;
        while at < need {
            let len = usize::from(u16::from_be_bytes([buf[at], buf[at + 1]]));
            records.push(buf[at + 4..at + len].to_vec());
            at += len;
        }
        Ok(records)
    }

    /// OliviaDB's own randomizing module, OLVHASH1, for HDAM and PHDAM databases whose DBD
    /// names `module` in RMNAME= (`"*"`: every module not registered by its own name). IMS
    /// places the roots with the module the DBD names; the library includes no vendor module,
    /// so a database whose module is registered neither way is refused when first used, naming
    /// it. Registering OLVHASH1 is the choice of OliviaDB's order of roots; the data are the
    /// same. C ABI 15; not in client mode (the server's `randomizers` decide there).
    pub fn register_olvhash1(&self, module: &str) -> Result<()> {
        let Some(f) = self.api.register_olvhash1 else {
            return Err(Error::Load(format!("the library has C ABI version {}; register_olvhash1 needs 15", unsafe { (self.api.abi_version)() })));
        };
        let n = cstr(module)?;
        let rc = unsafe { f(self.ptr, n.as_ptr()) };
        self.check(rc, &format!("register OLVHASH1 as {module}"))
    }

    /// Whether the system is bound to a DL/I server (client mode).
    pub fn is_remote(&self) -> bool {
        self.api.is_remote.is_some_and(|f| unsafe { f(self.ptr) } == 1)
    }

    /// Client mode, after [`Error::Lost`]: connect again (the same session) and say whether
    /// the last commit point asked for committed.
    pub fn outcome(&self) -> Result<bool> {
        let Some(f) = self.api.outcome else { return Err(Error::Load("client mode needs C ABI 14".into())) };
        match unsafe { f(self.ptr) } {
            1 => Ok(true),
            0 => Ok(false),
            -5 => Err(Error::Lost(self.api.error("outcome").to_string())),
            _ => Err(self.api.error("outcome")),
        }
    }

    /// Schedule a program with PSB `psb`. The program ends with [`Program::terminate`]
    /// (commit) or [`Program::abort`] (backout); dropping it aborts it.
    pub fn schedule(&self, psb: &str, runtime: Runtime) -> Result<Program<'_>> {
        let n = cstr(psb)?;
        let ptr = unsafe { (self.api.schedule)(self.ptr, n.as_ptr(), runtime.code()) };
        if ptr.is_null() {
            return Err(self.api.error(&format!("schedule {psb}")));
        }
        Ok(Program { api: self.api.clone(), ptr, runtime, _system: PhantomData })
    }
}

impl Drop for System {
    fn drop(&mut self) {
        unsafe { (self.api.close)(self.ptr) }
    }
}

/// A scheduled program (`oliviadb_program`): its PCBs, its DL/I calls, its unit of work.
/// A program is used by one thread at a time.
pub struct Program<'s> {
    api: Arc<ffi::Api>,
    ptr: *mut c_void,
    runtime: Runtime,
    _system: PhantomData<&'s System>,
}

// One thread at a time (`&mut self` on calls), on any thread.
unsafe impl Send for Program<'_> {}

impl fmt::Debug for Program<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Program").field("runtime", &self.runtime).finish_non_exhaustive()
    }
}

impl Program<'_> {
    /// The program's storage representation.
    pub fn runtime(&self) -> Runtime {
        self.runtime
    }

    /// Number of PCBs: the I/O PCB (index 0) and the PSB's PCBs (1..).
    pub fn pcb_count(&self) -> usize {
        unsafe { (self.api.pcb_count)(self.ptr) }.max(0) as usize
    }

    /// Bytes of the I/O area the library may read or write for calls on PCB `pcb` (the
    /// longest segment it can return).
    pub fn io_size(&self, pcb: usize) -> usize {
        unsafe { (self.api.io_size)(self.ptr, pcb as c_int) }
    }

    /// A copy of PCB `pcb`'s mask as the last call left it.
    pub fn pcb(&self, pcb: usize) -> Result<Pcb> {
        if pcb >= self.pcb_count() {
            return Err(Error::Argument(format!("PCB {pcb}: the program has {} PCBs", self.pcb_count())));
        }
        let len = unsafe { (self.api.mask_len)(self.ptr, pcb as c_int) };
        let addr = unsafe { (self.api.pcb_address)(self.ptr, pcb as c_int) };
        if addr.is_null() {
            return Err(self.api.error("PCB address"));
        }
        // The mask lives in the library's storage for the life of the program.
        let bytes = unsafe { std::slice::from_raw_parts(addr as *const u8, len) }.to_vec();
        Ok(Pcb::new(bytes, pcb == 0, self.runtime.big_endian()))
    }

    /// A database call on PCB `pcb` (1.. for the PSB's PCBs): function `func` (`GU`, `GN`,
    /// `GNP`, `GHU`, `ISRT`, `REPL`, `DLET`, ...; padded to 4 bytes with blanks), the I/O
    /// area and the SSAs ([`Ssa`], or bytes of your own). Names and function codes are
    /// ASCII: for [`Runtime::Ebcdic`] use [`Program::call_bytes`].
    pub fn call(&mut self, pcb: usize, func: &str, io: &mut [u8], ssas: &[&[u8]]) -> Result<Status> {
        if self.runtime == Runtime::Ebcdic {
            return Err(Error::Argument("the function code of an EBCDIC program is EBCDIC bytes: use call_bytes".into()));
        }
        let f = func_code(func)?;
        let mut args: Vec<Vec<u8>> = ssas.iter().map(|s| s.to_vec()).collect();
        let mut all: Vec<&mut [u8]> = Vec::with_capacity(args.len() + 1);
        all.push(io);
        all.extend(args.iter_mut().map(|a| a.as_mut_slice()));
        self.call_bytes(pcb, &f, &mut all)
    }

    /// A call with the function code as the program's bytes and every argument after the
    /// PCB with its length: database calls take the I/O area, then the SSAs; system service
    /// calls on the I/O PCB (`pcb` 0) take their argument areas (CHKP symbolic: I/O area
    /// length, I/O area, area length, area, ...; SETS and ROLS: I/O area, token). The library
    /// writes into the areas it returns data in.
    pub fn call_bytes(&mut self, pcb: usize, func: &[u8; 4], args: &mut [&mut [u8]]) -> Result<Status> {
        if pcb >= self.pcb_count() {
            return Err(Error::Argument(format!("PCB {pcb}: the program has {} PCBs", self.pcb_count())));
        }
        let a: Vec<ffi::Arg> = args.iter_mut().map(|s| ffi::Arg { ptr: s.as_mut_ptr().cast(), len: s.len() }).collect();
        let rc = unsafe { (self.api.call)(self.ptr, pcb as c_int, func.as_ptr().cast(), std::ptr::null_mut(), 0, a.as_ptr(), a.len() as c_int) };
        match rc {
            -1 => Err(self.api.error("call")),
            -2 => Err(Error::Abend(self.abend_code())),
            -3 => Err(Error::LockWait),
            -5 => Err(Error::Lost(self.api.error("call").to_string())),
            rc => Ok(Status::from_rc(rc)),
        }
    }

    /// A call site's layout (C ABI 16, `oliviadb_call_layout`; spec `dli-programs.md` 3.5): the
    /// layout of the I/O area of this program's next call through database PCB `pcb` (1: the
    /// PSB's first), as JSON of spec `schema.md` 4.1 with its `source` (`kind`, `name`, and
    /// `text`: the copybook the I/O area was compiled from); `variant` the REDEFINES variant the
    /// writes record (1-based; `None` for none). The layout is registered in the PCB's database
    /// (the same layout keeps its number) and the next call's writes of its segment record it,
    /// in process and through a DL/I server alike. Returns the layout's local number.
    pub fn call_layout(&mut self, pcb: usize, layout: &str, variant: Option<u32>) -> Result<u32> {
        let Some(f) = self.api.call_layout else {
            return Err(Error::Load(format!("the library has C ABI version {}; call_layout needs 16", unsafe { (self.api.abi_version)() })));
        };
        let j = cstr(layout)?;
        let v = match variant {
            Some(v) => i32::try_from(v).map_err(|_| Error::Argument(format!("variant {v}")))?,
            None => -1,
        };
        let pcb = c_int::try_from(pcb).map_err(|_| Error::Argument(format!("PCB {pcb}")))?;
        let n = unsafe { f(self.ptr, pcb, j.as_ptr(), layout.len(), v) };
        match n {
            -5 => Err(Error::Lost(self.api.error("call layout").to_string())),
            n if n < 0 => Err(self.api.error("call layout")),
            n => Ok(n as u32),
        }
    }

    /// The abend code after a call that ended the program abnormally.
    pub fn abend_code(&self) -> String {
        let p = unsafe { (self.api.abend_code)(self.ptr) };
        if p.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
        }
    }

    /// Sync point for a program that goes on: commit, release locks, positions reset.
    pub fn sync(&mut self) -> Result<()> {
        let rc = unsafe { (self.api.sync)(self.ptr) };
        match rc {
            0 => Ok(()),
            -5 => Err(Error::Lost(self.api.error("sync").to_string())),
            _ => Err(self.api.error("sync")),
        }
    }

    /// Back out the updates since the last sync point, release locks, go on.
    pub fn backout(&mut self) -> Result<()> {
        let rc = unsafe { (self.api.backout)(self.ptr) };
        match rc {
            0 => Ok(()),
            -5 => Err(Error::Lost(self.api.error("backout").to_string())),
            _ => Err(self.api.error("backout")),
        }
    }

    /// End the program normally: its updates are committed.
    pub fn terminate(mut self) -> Result<()> {
        let p = std::mem::replace(&mut self.ptr, std::ptr::null_mut());
        // oliviadb_terminate frees the program whatever it returns.
        let rc = unsafe { (self.api.terminate)(p) };
        match rc {
            0 => Ok(()),
            -5 => Err(Error::Lost(self.api.error("terminate").to_string())),
            _ => Err(self.api.error("terminate")),
        }
    }

    /// End the program abnormally: its uncommitted updates are discarded.
    pub fn abort(self) {
        drop(self)
    }
}

impl Drop for Program<'_> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.api.abort)(self.ptr) }
        }
    }
}

fn cstr(s: &str) -> Result<CString> {
    CString::new(s).map_err(|_| Error::Argument(format!("{s:?} contains a NUL byte")))
}

fn cstr_path(p: &Path) -> Result<CString> {
    let s = p.to_str().ok_or_else(|| Error::Argument(format!("{} is not UTF-8", p.display())))?;
    cstr(s)
}

fn func_code(func: &str) -> Result<[u8; 4]> {
    let b = func.as_bytes();
    if b.is_empty() || b.len() > 4 || !b.iter().all(|c| c.is_ascii_graphic()) {
        return Err(Error::Argument(format!("function code {func:?}: 1 to 4 ASCII characters")));
    }
    let mut f = [b' '; 4];
    f[..b.len()].copy_from_slice(b);
    Ok(f)
}

#[cfg(test)]
mod error_tests {
    use super::Error;

    /// The texts of OliviaDB/oliviadb#1053 and of a DL/I server's 403.
    #[test]
    fn a_damaged_store_and_a_missing_scope_are_told_apart() {
        let damaged = Error::Library("schedule ABPSB: corruption: /srv/stores/b: CURRENT is missing".into());
        assert!(damaged.is_store_damaged());
        assert_eq!((damaged.damaged_path(), damaged.http_status(), damaged.missing_scope()), (Some("/srv/stores/b"), None, None));

        let scope = Error::Library("schedule READPSB: PSB READPSB needs the write scope (oliviadb.write) (403)".into());
        assert_eq!((scope.http_status(), scope.missing_scope()), (Some(403), Some("oliviadb.write")));
        assert!(!scope.is_store_damaged());

        let other = Error::Library("define: no statement (line 1)".into());
        assert_eq!((other.is_store_damaged(), other.damaged_path(), other.http_status(), other.missing_scope()), (false, None, None, None));
        assert_eq!(Error::Lost("corruption: x".into()).damaged_path(), None);
    }
}
