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
    /// Key part field name.
    pub name: String,
    /// Schema type text (for example `"string(12)"` or `"int64"`).
    pub ty: String,
    /// `true` when this key part sorts in descending order.
    pub desc: bool,
}

/// One field: its number, name and type, as the schema language writes them.
#[derive(Clone, Debug)]
pub struct FieldDesc {
    /// 0: not written (`#[olv(field)]`); `oliviadb` keeps it in the schema's lock file.
    pub number: u32,
    /// `renamed from`: the field's former names.
    pub renamed_from: Vec<String>,
    /// Schema field name.
    pub name: String,
    /// Schema field type text.
    pub ty: String,
    /// `Some("")`: personal data of class `personal`; `Some(class)`.
    pub pii: Option<String>,
    /// Optional human-readable field label for catalog and UI display.
    pub label: Option<String>,
    /// Optional prose description emitted into the schema.
    pub description: Option<String>,
    /// The field may have no value (`optional`).
    pub optional: bool,
}

/// A record type as `#[derive(Node)]` describes it.
#[derive(Clone, Debug)]
pub struct NodeDesc {
    /// Schema node type name.
    pub name: String,
    /// Function returning the parent node's descriptor, or `None` for an aggregate root.
    pub parent: Option<fn() -> NodeDesc>,
    /// `true` when children preserve insertion order (`ordered`).
    pub ordered: bool,
    /// `true` when keys are unique under their parent (`unique`).
    pub unique: bool,
    /// Twins (a child) or duplicate root keys (an aggregate).
    pub duplicate: bool,
    /// Optional aggregate root declaration metadata.
    pub root: Option<String>,
    /// Optional data-subject identifier expression for erasure/export.
    pub subject: Option<String>,
    /// Optional history retention policy clause.
    pub history: Option<String>,
    /// Ordered key parts forming this node's level key.
    pub keys: Vec<KeyPart>,
    /// Non-key field descriptors declared on this node.
    pub fields: Vec<FieldDesc>,
    /// `removed NAME`: fields gone on purpose.
    pub removed: Vec<String>,
}

/// One case of a `variant on`, as `#[derive(Variant)]` describes it.
#[derive(Clone, Debug)]
pub struct CaseDesc {
    /// The enum member.
    pub member: String,
    /// Its stored code.
    pub code: String,
    /// Case-specific fields present when the discriminator selects this case.
    pub fields: Vec<FieldDesc>,
}

/// The `variant on` of a record type: the discriminator, its field number (0: not written) and the
/// cases in the order of the enum.
#[derive(Clone, Debug)]
pub struct VariantDesc {
    /// Discriminator field name.
    pub discriminator: String,
    /// Field number of the discriminator (`0` if managed in the lock file).
    pub number: u32,
    /// Variant cases in declaration order.
    pub cases: Vec<CaseDesc>,
}

impl VariantDesc {
    /// The schema type of the discriminator.
    pub(crate) fn enum_type(&self) -> String {
        let members: Vec<String> = self.cases.iter().map(|c| format!("{} = {}", ident(&c.member), quote(&c.code))).collect();
        format!("enum {{ {} }}", members.join(", "))
    }
}

/// What `#[derive(Node)]` implements.
pub trait Described {
    /// Returns the schema descriptor for this record type.
    fn describe() -> NodeDesc;
    /// Declared conditions, `(name, expression)` (`condition funds: after balance >= 0`).
    fn conditions() -> Vec<(String, String)> {
        Vec::new()
    }
    /// The `variant on` of a struct with an `#[olv(variant)]` field.
    fn variant() -> Option<VariantDesc> {
        None
    }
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
    /// (name, type path, fields, unique), for [`crate::model`].
    pub(crate) fn parts(&self) -> (&str, &str, &[String], bool) {
        (&self.name, &self.on, &self.fields, self.unique)
    }

    /// Declares an index named `name` on node type `T` over `fields` (append `" desc"` for descending parts).
    pub fn new<T: Described>(name: &str, fields: &[&str]) -> Index {
        Index { name: name.into(), on: T::describe().path(), fields: fields.iter().map(|s| s.to_string()).collect(), unique: false, asynchronous: false }
    }
    /// Marks this index as unique (enforced on write).
    pub fn unique(mut self) -> Self {
        self.unique = true;
        self
    }
    /// Marks this index as asynchronously maintained after commit.
    pub fn asynchronous(mut self) -> Self {
        self.asynchronous = true;
        self
    }
}

/// Refuses a grant whose path ends wrong for its verb, in the server's words.
fn check_grant(profile: &str, text: &str) -> Result<(), SchemaError> {
    let mut words = text.split("//").next().unwrap_or("").split_whitespace();
    let mut verb = words.next();
    if verb == Some("propose") {
        verb = words.next();
    }
    let (Some(verb), Some(path)) = (verb, words.next()) else { return Ok(()) };
    let last = path.rsplit('/').next().unwrap_or(path);
    let key = last == "*" || (last.len() > 2 && last.starts_with('{') && last.ends_with('}'));
    let why = match verb {
        "get" | "update" | "delete" if !key && last != "**" => "names one node: end the path with a key ({name} or *)",
        "list" | "range" | "insert" if key || last == "**" => "names a type of nodes: end the path with a type",
        _ => return Ok(()),
    };
    Err(SchemaError::Invalid(format!("profile {profile}: {verb} {path}: {verb} {why}")))
}

/// The profile statements of the schema language, checked when the schema is written so that a
/// typing slip is reported by the program that declares it and not by the server at its start.
/// Of a grant line only the end of its path is checked here.
fn check_setting(profile: &str, text: &str) -> Result<(), SchemaError> {
    check_grant(profile, text)?;
    // The words and marks of the line: a string is one token, a comment ends it.
    let mut t: Vec<String> = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '/' && chars.peek() == Some(&'/') {
            while chars.next().is_some_and(|c| c != '\n') {}
        } else if c == '"' || c == '`' {
            while let Some(n) = chars.next() {
                if n == '\\' {
                    chars.next();
                } else if n == c {
                    break;
                }
            }
            t.push(if c == '"' { "\"" } else { "name" }.into());
        } else if c.is_ascii_alphanumeric() || "_#@$-.".contains(c) {
            let mut word = c.to_string();
            while let Some(n) = chars.next_if(|n| n.is_ascii_alphanumeric() || "_#@$-.".contains(*n)) {
                word.push(n);
            }
            t.push(word);
        } else if !c.is_whitespace() {
            let two = c == '!' && chars.next_if_eq(&'=').is_some();
            t.push(if two { "!=".into() } else { c.to_string() });
        }
    }
    let t: Vec<&str> = t.iter().map(String::as_str).collect();
    let name = |s: &str| s.starts_with(|c: char| c.is_ascii_alphabetic() || "_#@$".contains(c));
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let duration = |s: &str| {
        let unit = s.trim_start_matches(|c: char| c.is_ascii_digit());
        unit.len() < s.len() && ["ms", "s", "min", "m", "h", "d", "w", "y"].contains(&unit)
    };
    // `A, B, C`
    let names = |t: &[&str]| t.len() % 2 == 1 && t.iter().enumerate().all(|(i, s)| if i % 2 == 0 { name(s) } else { *s == "," });
    let cross = |mut t: &[&str]| {
        if let ["max", n, "records", rest @ ..] = t {
            if !(number(n) && n.parse::<u32>().is_ok_and(|n| n >= 2)) {
                return false;
            }
            t = rest;
        }
        match t {
            [] => true,
            ["on", "(", list @ .., ")"] => names(list),
            _ => false,
        }
    };
    let consistency = |t: &[&str]| {
        let rest = match t {
            ["strong", rest @ ..] => rest,
            ["follower", "max_lag", d, rest @ ..] if duration(d) => rest,
            ["follower", rest @ ..] => rest,
            _ => return false,
        };
        matches!(rest, [] | [",", "as_of", "allowed"])
    };
    let (form, fits): (&str, bool) = match t.as_slice() {
        ["get" | "list" | "range" | "update" | "insert" | "delete" | "lookup" | "search" | "watch" | "propose", ..] => return Ok(()),
        ["identity", rest @ ..] => ("identity KIND ATTRIBUTE \"VALUE\"", matches!(rest, [k, a, "\""] if name(k) && name(a))),
        ["mode", rest @ ..] => ("mode enforce|observe", matches!(rest, ["enforce" | "observe"])),
        ["consistency", rest @ ..] => ("consistency strong|follower [max_lag DURATION][, as_of allowed]", consistency(rest)),
        ["txn", rest @ ..] => (
            "txn scope aggregate | txn scope cross [max N records] [on (A, B)], N at least 2",
            match rest {
                ["scope", "aggregate"] => true,
                ["scope", "cross", rest @ ..] => cross(rest),
                _ => false,
            },
        ),
        ["purpose", rest @ ..] => ("purpose \"TEXT\"", rest == ["\""]),
        ["idempotency", rest @ ..] => ("idempotency keep DURATION (1h, 7d)", matches!(rest, ["keep", d] if duration(d))),
        ["rows", rest @ ..] => (
            "rows TYPE all | rows TYPE via FIELD | rows TYPE where FIELD =|!=|in VALUES",
            // The type path is several tokens (`Customer/Order`, `Order/{id}`).
            rest.iter().position(|s| ["all", "via", "where"].contains(s)).is_some_and(|i| {
                i > 0
                    && match &rest[i..] {
                        ["all"] => true,
                        ["via", f] => name(f),
                        ["where", f, "=" | "!=" | "in", _, ..] => name(f),
                        _ => false,
                    }
            }),
        ),
        ["mask", rest @ ..] => (
            "mask TYPE.FIELD redact|token|partial(N)|partial(N, fixed)",
            match rest {
                [.., "redact" | "token"] => rest.len() > 1,
                [_, .., "partial", "(", n, ")"] | [_, .., "partial", "(", n, ",", "fixed", ")"] => number(n),
                _ => false,
            },
        ),
        ["pii", rest @ ..] => (
            "pii masked [on AGGREGATE, ...]",
            match rest {
                ["masked"] => true,
                ["masked", "on", list @ ..] => names(list),
                _ => false,
            },
        ),
        ["approve", rest @ ..] => ("approve proposals of PROFILE, ...", matches!(rest, ["proposals", "of", list @ ..] if names(list))),
        ["quota", rest @ ..] => ("quota N calls/s|min|h", matches!(rest, [n, "calls", "/", "s" | "min" | "h"] if number(n))),
        ["ims", rest @ ..] => ("ims { ... }", rest.first() == Some(&"{") && rest.last() == Some(&"}")),
        _ => {
            return Err(SchemaError::Invalid(format!(
                "profile {profile:?}: setting {text:?}: a setting starts with identity, mode, consistency, \
                 txn scope, purpose, idempotency, rows, mask, pii masked, approve proposals, quota or ims"
            )))
        }
    };
    if fits {
        Ok(())
    } else {
        Err(SchemaError::Invalid(format!("profile {profile:?}: setting {text:?}: write it as {form}")))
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
    /// Creates an access profile named `name`.
    pub fn new(name: &str) -> Profile {
        Profile { name: name.into(), who: String::new(), lines: vec![] }
    }
    /// Binds this profile to service principal `s` (`for service "..."`).
    pub fn service(mut self, s: &str) -> Self {
        self.who = format!(" for service {}", quote(s));
        self
    }
    /// Binds this profile to agent principal `s` (`for agent "..."`).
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
    /// Exit status code returned by `oliviadb schema plan` (`0` when compatible).
    pub code: i32,
    /// Combined standard output and error produced by `oliviadb schema plan`.
    pub text: String,
}

/// An error of the tools (not of the schema: `oliviadb schema check` reports those).
#[derive(Debug)]
pub enum SchemaError {
    /// Invalid schema builder configuration or missing prerequisite.
    Invalid(String),
    /// Filesystem or subprocess I/O failure while running `oliviadb`.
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

/// One line of a field.
fn field_line(f: &FieldDesc, ind: &str, out: &mut String) {
    let number = if f.number == 0 { String::new() } else { format!("{} ", f.number) };
    write!(out, "{ind}{number}{}: {}", ident(&f.name), f.ty).unwrap();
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

/// The classes of one schema file, in the order registered.
#[derive(Clone, Debug)]
pub struct Schema {
    name: String,
    version: u32,
    nodes: Vec<NodeDesc>,
    conditions: Vec<(String, String, String)>,
    indexes: Vec<Index>,
    profiles: Vec<Profile>,
    /// (type path, its variant).
    variants: Vec<(String, VariantDesc)>,
}

impl Schema {
    /// Creates a code-first schema builder with `name` and schema `version`.
    pub fn new(name: &str, version: u32) -> Schema {
        Schema { name: name.into(), version, nodes: vec![], conditions: vec![], indexes: vec![], profiles: vec![], variants: vec![] }
    }
    pub(crate) fn nodes(&self) -> &[NodeDesc] {
        &self.nodes
    }

    pub(crate) fn variant_of(&self, path: &str) -> Option<&VariantDesc> {
        self.variants.iter().find(|v| v.0 == path).map(|v| &v.1)
    }

    pub(crate) fn indexes(&self) -> &[Index] {
        &self.indexes
    }

    /// Registers aggregate or child node type `T` in this schema.
    pub fn node<T: Described>(mut self) -> Self {
        let n = T::describe();
        let path = n.path();
        self.conditions.extend(T::conditions().into_iter().map(|(name, expr)| (path.clone(), name, expr)));
        self.variants.extend(T::variant().map(|v| (path, v)));
        self.nodes.push(n);
        self
    }
    /// Registers a secondary [`Index`] in this schema.
    pub fn index(mut self, i: Index) -> Self {
        self.indexes.push(i);
        self
    }
    /// Registers an access [`Profile`] in this schema.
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
            field_line(f, &format!("{ind}  "), out);
        }
        if let Some(v) = self.variant_of(&n.path()) {
            let mut used = |number: u32| {
                if number != 0 && !numbers.insert(number) {
                    return Err(SchemaError::Invalid(format!("{}: field number {number} used twice", n.name)));
                }
                Ok(())
            };
            used(v.number)?;
            let number = if v.number == 0 { String::new() } else { format!("{} ", v.number) };
            let disc = ident(&v.discriminator);
            writeln!(out, "{ind}  {number}{disc}: {}", v.enum_type()).unwrap();
            writeln!(out, "{ind}  variant on {disc} {{").unwrap();
            // Cases with the same fields share one block: a field's name is in one block only.
            let mut blocks: Vec<(String, Vec<String>, &CaseDesc)> = vec![];
            for c in &v.cases {
                let mut lines = String::new();
                for f in &c.fields {
                    field_line(f, &format!("{ind}      "), &mut lines);
                }
                match blocks.iter_mut().find(|b| !lines.is_empty() && b.0 == lines) {
                    Some(b) => b.1.push(ident(&c.member)),
                    None => blocks.push((lines, vec![ident(&c.member)], c)),
                }
            }
            for (lines, members, c) in blocks {
                for f in &c.fields {
                    used(f.number)?;
                }
                writeln!(out, "{ind}    {} {{", members.join(", ")).unwrap();
                out.push_str(&lines);
                writeln!(out, "{ind}    }}").unwrap();
            }
            writeln!(out, "{ind}  }}").unwrap();
        }
        let path = n.path();
        for (_, name, expr) in self.conditions.iter().filter(|(p, _, _)| *p == path) {
            writeln!(out, "{ind}  condition {}: {expr}", ident(name)).unwrap();
        }
        for c in self.nodes.iter().filter(|c| c.parent_path().as_deref() == Some(path.as_str())) {
            self.emit(c, &format!("{ind}  "), out)?;
        }
        writeln!(out, "{ind}}}").unwrap();
        Ok(())
    }

    /// What the schema leaves unsaid and a later release reads differently: a keyed child that is
    /// marked neither `unique` nor `duplicate`. [`Schema::write`], the command line and the build
    /// script helper print these lines.
    pub fn warnings(&self) -> Vec<String> {
        let unsaid = |n: &&NodeDesc| n.parent.is_some() && !n.keys.is_empty() && !n.unique && !n.duplicate;
        self.nodes
            .iter()
            .filter(unsaid)
            .map(|n| {
                let parent = n.parent.map(|p| p().name).unwrap_or_default();
                format!("{parent}/{}: says neither unique nor duplicate; 0.7 emits duplicate, 0.8 will emit unique; write the one you mean", n.name)
            })
            .collect()
    }

    fn print_warnings(&self) {
        for w in self.warnings() {
            eprintln!("warning: oliviadb schema: {w}");
        }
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
                check_setting(&p.name, l)?;
                writeln!(out, "  {l}").unwrap();
            }
            out.push_str("}\n");
        }
        Ok(out)
    }

    /// Renders this schema as `.olv` text and writes it to `path`.
    pub fn write(&self, path: impl AsRef<Path>) -> Result<(), SchemaError> {
        let p = path.as_ref();
        self.print_warnings();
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
            std::fs::write(&new, self.olv()?).map_err(|e| SchemaError::Io(format!("{}: {e}", new.display())))?;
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
        self.print_warnings();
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
        schema.print_warnings();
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
        for w in schema.warnings() {
            println!("cargo:warning=oliviadb schema: {w}");
        }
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

#[cfg(test)]
mod setting_tests {
    use super::check_setting;

    #[test]
    fn statements_of_the_schema_language_are_accepted() {
        for line in [
            "identity oidc client \"support-ui\"",
            "mode observe",
            "consistency follower max_lag 2s, as_of allowed",
            "txn scope cross max 100 records on (Item)",
            "purpose \"support // tickets\"",
            "idempotency keep 7d",
            "rows Item where id in (\"a\", \"b\")",
            "rows Customer/Order where status != \"x\"",
            "rows Item via owner",
            "mask Item.id partial(4, fixed)",
            "mask Customer/Order.note redact",
            "pii masked on Item",
            "approve proposals of agent_a, agent_b",
            "quota 10 calls/min",
            "txn scope cross  // the default bound",
            "get Customer/{id}/**",
            "propose update Item/{id}",
        ] {
            check_setting("app", line).unwrap_or_else(|e| panic!("{line}: {e}"));
        }
    }

    #[test]
    fn a_grant_ends_with_a_key_or_a_type_as_its_verb_says() {
        for line in ["get Item/{id}/**", "update Item/{id}/Part/*", "list Item limit 100", "insert Item/{id}/Part", "insert Item/**/Note"] {
            check_setting("app", line).unwrap_or_else(|e| panic!("{line}: {e}"));
        }
        let one = "names one node: end the path with a key ({name} or *)";
        let many = "names a type of nodes: end the path with a type";
        for (line, expected) in [
            ("update Item/{id}/Part", format!("update Item/{{id}}/Part: update {one}")),
            ("get Item", format!("get Item: get {one}")),
            ("delete Item  // all of them", format!("delete Item: delete {one}")),
            ("propose update Item", format!("update Item: update {one}")),
            ("list Item/{id}", format!("list Item/{{id}}: list {many}")),
            ("insert Item/{id}/**", format!("insert Item/{{id}}/**: insert {many}")),
        ] {
            let message = check_setting("app", line).unwrap_err().to_string();
            assert!(message.ends_with(&format!("profile app: {expected}")), "{message}");
        }
    }

    #[test]
    fn a_slip_is_refused_by_the_program_that_declares_it() {
        for (line, form) in [
            ("txn scope cross max 100", "max N records"),
            ("txn scope cross max 1 records", "at least 2"),
            ("idempotency keep 1 day", "idempotency keep DURATION"),
            ("consistency eventual", "consistency strong|follower"),
            ("quota 10/min", "quota N calls"),
            ("isolation serializable", "a setting starts with"),
        ] {
            let message = check_setting("app", line).unwrap_err().to_string();
            assert!(message.contains(form) && message.contains("\"app\""), "{message}");
        }
    }
}
