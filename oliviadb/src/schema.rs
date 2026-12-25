// SPDX-License-Identifier: Apache-2.0
//! Code-first schemas: structs that derive [`Node`](derive@crate::Node) become the `.olv` schema
//! text (docs/schema-language.md). The `.olv` is the source of truth; this module writes it in the
//! layout of `oliviadb schema fmt` and leaves every check to `oliviadb schema check`.
//!
//! ```
//! use oliviadb::schema::Schema;
//!
//! #[derive(oliviadb::Node)]
//! #[olv(aggregate)]
//! struct Customer {
//!     #[olv(key, ty = "string(12)")]
//!     id: String,
//!     #[olv(field = 1, ty = "string(80)", pii = "name")]
//!     name: String,
//! }
//!
//! let text = Schema::new("bank", 1).node::<Customer>().olv().unwrap();
//! assert!(text.contains("1 name: string(80) pii(name)"));
//! ```
//!
//! Tools: [`Schema::plan`] runs `oliviadb schema plan` against the deployed schema, [`cli::run`]
//! is a command line for a small binary of yours (`emit`, `plan`), [`build::emit`] is for a
//! `build.rs` that depends on the crate holding the schema types, and [`Schema::deploy_dev`] is
//! the opt-in, development-only deploy.

use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

/// The variable that switches the development-only deploy on.
pub const DEV_DEPLOY_ENV: &str = "OLIVIADB_DEV_AUTO_DEPLOY";

/// One key part of a record type.
#[derive(Clone, Debug)]
pub struct KeyPart {
    pub name: String,
    pub ty: String,
    pub desc: bool,
}

/// One field: its number, name and type, as the schema language writes them.
#[derive(Clone, Debug)]
pub struct FieldDesc {
    /// 0: not written (`#[olv(field)]`); `oliviadb` keeps it in the schema's lock file.
    pub number: u32,
    /// `renamed from`: the field's former names.
    pub renamed_from: Vec<String>,
    pub name: String,
    pub ty: String,
    /// `Some("")`: personal data of class `personal`; `Some(class)`.
    pub pii: Option<String>,
    pub label: Option<String>,
    pub description: Option<String>,
    /// The field may have no value (`optional`).
    pub optional: bool,
}

/// A record type as `#[derive(Node)]` describes it.
#[derive(Clone, Debug)]
pub struct NodeDesc {
    pub name: String,
    pub parent: Option<fn() -> NodeDesc>,
    pub ordered: bool,
    pub unique: bool,
    /// Twins (a child) or duplicate root keys (an aggregate).
    pub duplicate: bool,
    pub root: Option<String>,
    pub subject: Option<String>,
    pub history: Option<String>,
    pub keys: Vec<KeyPart>,
    pub fields: Vec<FieldDesc>,
    /// `removed NAME`: fields gone on purpose.
    pub removed: Vec<String>,
}

/// What `#[derive(Node)]` implements.
pub trait Described {
    fn describe() -> NodeDesc;
}

impl NodeDesc {
    /// `Customer/Account`: the type's path from its aggregate.
    pub fn path(&self) -> String {
        match self.parent {
            Some(p) => format!("{}/{}", p().path(), self.name),
            None => self.name.clone(),
        }
    }
    fn parent_path(&self) -> Option<String> {
        self.parent.map(|p| p().path())
    }
}

/// An index: `index NAME on PATH(FIELD [desc], ...) [unique] [async]`.
#[derive(Clone, Debug)]
pub struct Index {
    name: String,
    on: String,
    fields: Vec<String>,
    unique: bool,
    asynchronous: bool,
}

impl Index {
    pub fn new<T: Described>(name: &str, fields: &[&str]) -> Index {
        Index { name: name.into(), on: T::describe().path(), fields: fields.iter().map(|s| s.to_string()).collect(), unique: false, asynchronous: false }
    }
    pub fn unique(mut self) -> Self {
        self.unique = true;
        self
    }
    pub fn asynchronous(mut self) -> Self {
        self.asynchronous = true;
        self
    }
}

/// A profile; its settings and grants are written as the schema language writes them.
#[derive(Clone, Debug)]
pub struct Profile {
    name: String,
    who: String,
    lines: Vec<String>,
}

impl Profile {
    pub fn new(name: &str) -> Profile {
        Profile { name: name.into(), who: String::new(), lines: vec![] }
    }
    pub fn service(mut self, s: &str) -> Self {
        self.who = format!(" for service {}", quote(s));
        self
    }
    pub fn agent(mut self, s: &str) -> Self {
        self.who = format!(" for agent {}", quote(s));
        self
    }
    /// A setting or a grant line (`consistency strong`, `get Customer/{id}/**`).
    pub fn line(mut self, l: &str) -> Self {
        self.lines.push(l.into());
        self
    }
}

/// The plan of a schema against a deployed one: `oliviadb schema plan`'s exit code and text.
#[derive(Debug)]
pub struct Plan {
    pub code: i32,
    pub text: String,
}

/// An error of the tools (not of the schema: `oliviadb schema check` reports those).
#[derive(Debug)]
pub enum SchemaError {
    Invalid(String),
    Io(String),
    /// `oliviadb schema plan` refused the change, or the dev deploy is off.
    DeployRefused(String),
}

impl std::fmt::Display for SchemaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SchemaError::Invalid(m) | SchemaError::Io(m) | SchemaError::DeployRefused(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for SchemaError {}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\t', "\\t"))
}

fn ident(s: &str) -> String {
    let ok = !s.is_empty()
        && s.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || "_#@$".contains(c))
        && s.chars().all(|c| c.is_ascii_alphanumeric() || "_#@$-".contains(c))
        && !s.ends_with('-');
    if ok {
        s.to_string()
    } else {
        format!("`{s}`")
    }
}

/// The classes of one schema file, in the order registered.
#[derive(Clone, Debug)]
pub struct Schema {
    name: String,
    version: u32,
    nodes: Vec<NodeDesc>,
    indexes: Vec<Index>,
    profiles: Vec<Profile>,
}

impl Schema {
    pub fn new(name: &str, version: u32) -> Schema {
        Schema { name: name.into(), version, nodes: vec![], indexes: vec![], profiles: vec![] }
    }
    pub fn node<T: Described>(mut self) -> Self {
        self.nodes.push(T::describe());
        self
    }
    pub fn index(mut self, i: Index) -> Self {
        self.indexes.push(i);
        self
    }
    pub fn profile(mut self, p: Profile) -> Self {
        self.profiles.push(p);
        self
    }

    fn emit(&self, n: &NodeDesc, ind: &str, out: &mut String) -> Result<(), SchemaError> {
        let mut key_names = std::collections::HashSet::new();
        let mut keys = Vec::with_capacity(n.keys.len());
        for k in &n.keys {
            if !key_names.insert(k.name.as_str()) {
                return Err(SchemaError::Invalid(format!("{}: duplicate key part {}", n.name, k.name)));
            }
            keys.push(format!("{}: {}{}", ident(&k.name), k.ty, if k.desc { " desc" } else { "" }));
        }
        let mut numbers = std::collections::HashSet::new();
        for f in &n.fields {
            if f.number != 0 && !numbers.insert(f.number) {
                return Err(SchemaError::Invalid(format!("{}: field number {} used twice", n.name, f.number)));
            }
        }
        if n.parent.is_none() {
            let root = n.root.as_ref().map(|r| format!(" root {}", ident(r))).unwrap_or_default();
            writeln!(out, "aggregate {}{root} {{", ident(&n.name)).unwrap();
            if !keys.is_empty() {
                writeln!(out, "{ind}  key {}{}", keys.join(", "), if n.duplicate { " duplicate" } else { "" }).unwrap();
            } else if n.ordered {
                writeln!(out, "{ind}  ordered").unwrap();
            }
            if let Some(h) = &n.history {
                writeln!(out, "{ind}  history {h}").unwrap();
            }
            if let Some(s) = &n.subject {
                writeln!(out, "{ind}  subject {}", ident(s)).unwrap();
            }
        } else if keys.is_empty() {
            writeln!(out, "{ind}child {}{} {{", ident(&n.name), if n.ordered { " ordered" } else { "" }).unwrap();
        } else {
            writeln!(out, "{ind}child {} [{}] {} {{", ident(&n.name), keys.join(", "), if n.unique { "unique" } else { "duplicate" }).unwrap();
        }
        for name in &n.removed {
            writeln!(out, "{ind}  removed {}", ident(name)).unwrap();
        }
        for f in &n.fields {
            let number = if f.number == 0 { String::new() } else { format!("{} ", f.number) };
            write!(out, "{ind}  {number}{}: {}", ident(&f.name), f.ty).unwrap();
            for old in &f.renamed_from {
                write!(out, " renamed from {}", ident(old)).unwrap();
            }
            if f.optional {
                out.push_str(" optional");
            }
            match f.pii.as_deref() {
                None => {}
                Some("") => out.push_str(" pii"),
                Some(c) => write!(out, " pii({c})").unwrap(),
            }
            if let Some(l) = &f.label {
                write!(out, " {}", quote(l)).unwrap();
            }
            if let Some(d) = &f.description {
                write!(out, " description {}", quote(d)).unwrap();
            }
            out.push('\n');
        }
        let path = n.path();
        for c in self.nodes.iter().filter(|c| c.parent_path().as_deref() == Some(path.as_str())) {
            self.emit(c, &format!("{ind}  "), out)?;
        }
        writeln!(out, "{ind}}}").unwrap();
        Ok(())
    }

    /// The schema as `.olv` text, in the canonical layout.
    pub fn olv(&self) -> Result<String, SchemaError> {
        let mut out = format!("schema {} version {}\n", ident(&self.name), self.version);
        for n in &self.nodes {
            if let Some(p) = n.parent_path() {
                if !self.nodes.iter().any(|x| x.path() == p) {
                    return Err(SchemaError::Invalid(format!("{}: its parent {p} is not in the schema (register it with .node::<Parent>())", n.name)));
                }
            }
        }
        for n in self.nodes.iter().filter(|n| n.parent.is_none()) {
            out.push('\n');
            self.emit(n, "", &mut out)?;
        }
        for (i, x) in self.indexes.iter().enumerate() {
            if i == 0 {
                out.push('\n');
            }
            if !self.nodes.iter().any(|n| n.path() == x.on) {
                return Err(SchemaError::Invalid(format!("index {}: {} is not a type of this schema", x.name, x.on)));
            }
            let flags = format!("{}{}", if x.unique { " unique" } else { "" }, if x.asynchronous { " async" } else { "" });
            writeln!(out, "index {} on {}({}){flags}", ident(&x.name), x.on, x.fields.join(", ")).unwrap();
        }
        for p in &self.profiles {
            writeln!(out, "\nprofile {}{} {{", ident(&p.name), p.who).unwrap();
            let has_consistency = p.lines.iter().any(|l| l.trim_start().starts_with("consistency "));
            let has_txn = p.lines.iter().any(|l| l.trim_start().starts_with("txn scope "));
            if !has_consistency {
                writeln!(out, "  consistency strong").unwrap();
            }
            if !has_txn {
                writeln!(out, "  txn scope aggregate").unwrap();
            }
            for l in &p.lines {
                writeln!(out, "  {l}").unwrap();
            }
            out.push_str("}\n");
        }
        Ok(out)
    }

    pub fn write(&self, path: impl AsRef<Path>) -> Result<(), SchemaError> {
        let p = path.as_ref();
        std::fs::write(p, self.olv()?).map_err(|e| SchemaError::Io(format!("{}: {e}", p.display())))
    }

    /// `oliviadb schema plan` of this schema against a deployed file or store. The command is
    /// `$OLIVIADB_CLI`, else `oliviadb` on the path.
    pub fn plan(&self, deployed: impl AsRef<Path>) -> Result<Plan, SchemaError> {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("olv-plan-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| SchemaError::Io(e.to_string()))?;
        let result = (|| {
            let new = dir.join("new.olv");
            self.write(&new)?;
            let cli = std::env::var("OLIVIADB_CLI").unwrap_or_else(|_| "oliviadb".into());
            let o = Command::new(&cli)
                .args(["schema", "plan"])
                .arg(&new)
                .arg("--against")
                .arg(deployed.as_ref())
                .output()
                .map_err(|e| SchemaError::Io(format!("cannot run {cli} (set OLIVIADB_CLI): {e}")))?;
            let text = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
            Ok(Plan { code: o.status.code().unwrap_or(1), text })
        })();
        let _ = std::fs::remove_dir_all(&dir);
        result
    }

    /// DEVELOPMENT ONLY. Writes the schema to `target` (the file a development server names as its
    /// `schema`) when `OLIVIADB_DEV_AUTO_DEPLOY=1` is set and the plan against the file already
    /// there has no breaking change; `DeployRefused` otherwise. Returns whether it wrote.
    /// Production goes through `oliviadb schema plan` and a reviewed deploy.
    pub fn deploy_dev(&self, target: impl AsRef<Path>) -> Result<bool, SchemaError> {
        if std::env::var(DEV_DEPLOY_ENV).as_deref() != Ok("1") {
            return Err(SchemaError::DeployRefused(format!("dev auto-deploy is off: set {DEV_DEPLOY_ENV}=1 (development only)")));
        }
        let target = target.as_ref();
        let text = self.olv()?;
        if target.exists() {
            let p = self.plan(target)?;
            if p.code != 0 {
                return Err(SchemaError::DeployRefused(format!("schema plan refused the change:\n{}", p.text)));
            }
            if std::fs::read_to_string(target).is_ok_and(|t| t == text) {
                return Ok(false);
            }
        }
        std::fs::write(target, text).map_err(|e| SchemaError::Io(format!("{}: {e}", target.display())))?;
        Ok(true)
    }
}

/// A command line for a small binary of yours: `emit [--out FILE] [--plan DEPLOYED]`.
pub mod cli {
    use super::*;

    const USAGE: &str = "usage: emit [--out FILE] [--plan DEPLOYED]";

    /// Runs the command for `schema` with the arguments after the program name; returns the exit code
    /// (0 done, 1 failure, 2 wrong usage, 3 schema or plan refused).
    pub fn run(schema: &Schema, args: &[String]) -> i32 {
        let (mut out, mut plan) = (None, None);
        let mut it = args.iter();
        while let Some(a) = it.next() {
            match a.as_str() {
                "--help" | "-h" => {
                    println!("{USAGE}");
                    return 0;
                }
                "emit" => {}
                "--out" => match it.next() {
                    Some(v) => out = Some(v.clone()),
                    None => {
                        eprintln!("oliviadb schema: --out needs a value");
                        return 2;
                    }
                },
                "--plan" => match it.next() {
                    Some(v) => plan = Some(v.clone()),
                    None => {
                        eprintln!("oliviadb schema: --plan needs a value");
                        return 2;
                    }
                },
                other => {
                    eprintln!("oliviadb schema: unknown argument {other}\n{USAGE}");
                    return 2;
                }
            }
        }
        let text = match schema.olv() {
            Ok(t) => t,
            Err(e) => {
                eprintln!("oliviadb schema: {e}");
                return match e {
                    SchemaError::Invalid(_) | SchemaError::DeployRefused(_) => 3,
                    SchemaError::Io(_) => 1,
                };
            }
        };
        match &out {
            Some(f) => {
                if let Err(e) = std::fs::write(f, &text) {
                    eprintln!("oliviadb schema: {f}: {e}");
                    return 1;
                }
            }
            None => print!("{text}"),
        }
        let Some(deployed) = plan else { return 0 };
        match schema.plan(&deployed) {
            Ok(p) => {
                if out.is_some() {
                    print!("{}", p.text)
                } else {
                    eprint!("{}", p.text)
                }
                p.code
            }
            Err(e) => {
                eprintln!("oliviadb schema: {e}");
                match e {
                    SchemaError::Invalid(_) | SchemaError::DeployRefused(_) => 3,
                    SchemaError::Io(_) => 1,
                }
            }
        }
    }
}

/// For a `build.rs` whose `[build-dependencies]` include the crate that holds the schema types.
pub mod build {
    use super::*;

    /// Writes the schema's `.olv` to `path` when it changed, prints `cargo:rerun-if-changed=` for
    /// it, and, when `deployed` names a file or store, `cargo:warning=` lines with the plan
    /// (a refused plan fails the build).
    pub fn emit(schema: &Schema, path: impl AsRef<Path>, deployed: Option<&Path>) -> Result<(), SchemaError> {
        let path = path.as_ref();
        let text = schema.olv()?;
        if std::fs::read_to_string(path).map_or(true, |t| t != text) {
            std::fs::write(path, &text).map_err(|e| SchemaError::Io(format!("{}: {e}", path.display())))?;
        }
        println!("cargo:rerun-if-changed={}", path.display());
        if let Some(d) = deployed {
            let p = schema.plan(d)?;
            for l in p.text.lines() {
                println!("cargo:warning=oliviadb schema plan: {l}");
            }
            if p.code != 0 {
                return Err(SchemaError::DeployRefused(format!("schema plan refused the change:\n{}", p.text)));
            }
        }
        Ok(())
    }
}
