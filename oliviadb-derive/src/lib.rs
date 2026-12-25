// SPDX-License-Identifier: Apache-2.0
//! `#[derive(Node)]`: a struct is a record type of an OliviaDB schema (docs: Code-first schemas).
//!
//! ```ignore
//! #[derive(oliviadb::Node)]
//! #[olv(aggregate, history = "7y")]
//! struct Customer {
//!     #[olv(key, ty = "string(12)")]
//!     id: String,
//!     #[olv(field, ty = "string(80)", pii = "name", label = "Full name")]
//!     name: String,
//! }
//!
//! #[derive(oliviadb::Node)]
//! #[olv(child, parent = Customer, unique)]
//! struct Account {
//!     #[olv(key, ty = "string(20)")]
//!     number: String,
//!     #[olv(field)]
//!     active: bool,
//! }
//! ```
//!
//! On the struct: `aggregate` (a root type) or `child, parent = Type`; `name = "X"`, `root = "X"`,
//! `ordered`, `duplicate`, `unique`, `subject = "KEY"`, `history = "7y"`. On a field: `key` (with
//! `desc`) or `field` (`field = N` writes its number; else the schema's lock file keeps it),
//! `renamed_from = "old"`, `ty = "string(80)"` (the schema language's type; only
//! `bool`, the integer types and `f64` may leave it out), `pii` or `pii = "class"`, `label = "..."`,
//! `description = "..."`, `optional` (the field may have no value; a field of type `Option<T>` is
//! optional too, and `T` is what gives the type). A key part cannot be optional. Nothing is guessed: a field without a needed type is a
//! compile error naming it.

use proc_macro::TokenStream;
use quote::quote;
use syn::{parse_macro_input, spanned::Spanned, Data, DeriveInput, Error, Fields, LitInt, LitStr, Path, Token};

#[proc_macro_derive(Node, attributes(olv))]
pub fn node(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand(&input).unwrap_or_else(|e| e.to_compile_error()).into()
}

/// `Some(T)` for `Option<T>`.
fn option_inner(ty: &syn::Type) -> Option<&syn::Type> {
    let syn::Type::Path(p) = ty else { return None };
    let seg = p.path.segments.last()?;
    if seg.ident != "Option" {
        return None;
    }
    let syn::PathArguments::AngleBracketed(a) = &seg.arguments else { return None };
    match a.args.first()? {
        syn::GenericArgument::Type(t) => Some(t),
        _ => None,
    }
}

fn infer(ty: &syn::Type) -> Option<&'static str> {
    let syn::Type::Path(p) = ty else { return None };
    Some(match p.path.get_ident()?.to_string().as_str() {
        "bool" => "bool",
        "i8" => "int8",
        "i16" => "int16",
        "i32" => "int32",
        "i64" => "int64",
        "u8" => "uint8",
        "u16" => "uint16",
        "u32" => "uint32",
        "u64" => "uint64",
        "f64" => "float64",
        _ => return None,
    })
}

fn expand(input: &DeriveInput) -> syn::Result<proc_macro2::TokenStream> {
    let ident = &input.ident;
    let (mut name, mut root, mut subject, mut history) = (ident.to_string(), None::<String>, None::<String>, None::<String>);
    let (mut aggregate, mut child, mut ordered, mut duplicate, mut unique) = (false, false, false, false, false);
    let mut parent: Option<Path> = None;
    let mut removed: Vec<String> = vec![];
    for a in input.attrs.iter().filter(|a| a.path().is_ident("olv")) {
        a.parse_nested_meta(|m| {
            let id = m.path.get_ident().map(|i| i.to_string()).unwrap_or_default();
            match id.as_str() {
                "aggregate" => aggregate = true,
                "child" => child = true,
                "ordered" => ordered = true,
                "duplicate" => duplicate = true,
                "unique" => unique = true,
                "parent" => parent = Some(m.value()?.parse()?),
                "name" => name = m.value()?.parse::<LitStr>()?.value(),
                "root" => root = Some(m.value()?.parse::<LitStr>()?.value()),
                "subject" => subject = Some(m.value()?.parse::<LitStr>()?.value()),
                "history" => history = Some(m.value()?.parse::<LitStr>()?.value()),
                "removed" => removed.push(m.value()?.parse::<LitStr>()?.value()),
                _ => return Err(m.error("unknown olv attribute of a type")),
            }
            Ok(())
        })?;
    }
    if aggregate == child {
        return Err(Error::new(ident.span(), "#[olv(aggregate)] or #[olv(child, parent = Type)] is required, one of them"));
    }
    if child && parent.is_none() {
        return Err(Error::new(ident.span(), "a child needs `parent = Type`"));
    }
    if aggregate && parent.is_some() {
        return Err(Error::new(ident.span(), "an aggregate has no parent"));
    }
    let Data::Struct(s) = &input.data else { return Err(Error::new(ident.span(), "Node is for structs")) };
    let Fields::Named(named) = &s.fields else { return Err(Error::new(ident.span(), "Node needs named fields")) };
    let mut keys = vec![];
    let mut fields = vec![];
    for f in &named.named {
        let mut fname = f.ident.as_ref().expect("named").to_string();
        let (mut is_key, mut desc, mut number, mut ty) = (false, false, None::<LitInt>, None::<String>);
        let (mut pii, mut label, mut description) = (quote!(None), quote!(None), quote!(None));
        let (mut seen, mut optional, mut is_field) = (false, false, false);
        let mut renamed: Vec<String> = vec![];
        for a in f.attrs.iter().filter(|a| a.path().is_ident("olv")) {
            seen = true;
            a.parse_nested_meta(|m| {
                let id = m.path.get_ident().map(|i| i.to_string()).unwrap_or_default();
                match id.as_str() {
                    "key" => is_key = true,
                    "desc" => desc = true,
                    "optional" => optional = true,
                    "name" => fname = m.value()?.parse::<LitStr>()?.value(),
                    "field" => {
                        is_field = true;
                        if m.input.peek(Token![=]) {
                            number = Some(m.value()?.parse()?);
                        }
                    }
                    "renamed_from" => renamed.push(m.value()?.parse::<LitStr>()?.value()),
                    "ty" => ty = Some(m.value()?.parse::<LitStr>()?.value()),
                    "pii" => {
                        pii = if m.input.peek(Token![=]) {
                            let c = m.value()?.parse::<LitStr>()?.value();
                            quote!(Some(#c.to_string()))
                        } else {
                            quote!(Some(String::new()))
                        }
                    }
                    "label" => {
                        let v = m.value()?.parse::<LitStr>()?.value();
                        label = quote!(Some(#v.to_string()));
                    }
                    "description" => {
                        let v = m.value()?.parse::<LitStr>()?.value();
                        description = quote!(Some(#v.to_string()));
                    }
                    _ => return Err(m.error("unknown olv attribute of a field")),
                }
                Ok(())
            })?;
        }
        if !seen {
            return Err(Error::new(f.span(), format!("{fname}: add #[olv(key, ty = \"..\")] or #[olv(field)]")));
        }
        let inner = option_inner(&f.ty);
        optional |= inner.is_some();
        let ty = match ty.or_else(|| infer(inner.unwrap_or(&f.ty)).map(String::from)) {
            Some(t) => t,
            None => return Err(Error::new(f.span(), format!("{fname}: give its schema type, #[olv(.., ty = \"string(80)\")]"))),
        };
        if is_key == is_field {
            return Err(Error::new(f.span(), format!("{fname}: exactly one of `key` and `field`")));
        }
        if is_key && optional {
            return Err(Error::new(f.span(), format!("{fname}: a key part cannot be optional")));
        }
        if is_key {
            keys.push(quote!(::oliviadb::schema::KeyPart { name: #fname.to_string(), ty: #ty.to_string(), desc: #desc }));
        } else {
            let n: u32 = match &number {
                Some(lit) => lit.base10_parse()?,
                None => 0,
            };
            if number.is_some() && n == 0 {
                return Err(Error::new(f.span(), format!("{fname}: field numbers start at 1")));
            }
            fields.push(quote!(::oliviadb::schema::FieldDesc {
                number: #n, renamed_from: vec![#(#renamed.to_string()),*], name: #fname.to_string(), ty: #ty.to_string(), pii: #pii, label: #label, description: #description, optional: #optional
            }));
        }
    }
    let parent = match parent {
        Some(p) => quote!(Some(<#p as ::oliviadb::schema::Described>::describe)),
        None => quote!(None),
    };
    let opt = |o: &Option<String>| match o {
        Some(v) => quote!(Some(#v.to_string())),
        None => quote!(None),
    };
    let (root, subject, history) = (opt(&root), opt(&subject), opt(&history));
    Ok(quote! {
        impl ::oliviadb::schema::Described for #ident {
            fn describe() -> ::oliviadb::schema::NodeDesc {
                ::oliviadb::schema::NodeDesc {
                    name: #name.to_string(),
                    parent: #parent,
                    ordered: #ordered, unique: #unique, duplicate: #duplicate,
                    root: #root, subject: #subject, history: #history,
                    keys: vec![#(#keys),*],
                    fields: vec![#(#fields),*],
                    removed: vec![#(#removed.to_string()),*],
                }
            }
        }
    })
}
