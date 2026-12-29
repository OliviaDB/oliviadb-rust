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
//! optional too, and `T` is what gives the type). A root needs a key; a child may have none. A key part cannot be optional. Nothing is guessed: a field without a needed type is a
//! compile error naming it.
//!
//! `#[olv(model)]` beside `aggregate` or `child` makes the struct the model of
//! `oliviadb::model` as well: every field is a `model::Value`, `Children<C>` marked
//! `#[olv(children)]` or `Version` marked `#[olv(version)]`, and the struct gets a constant for
//! every field, collection and `condition(name = "[after] EXPRESSION")`.
//! `#[olv(projection = Type)]` declares some fields of `Type`'s node, to read only.
//! `#[olv(variant)]` (or `variant = N`) marks the field that holds the cases of a `variant on`, an enum of
//! `#[derive(Variant)]`.
//! `#[derive(Value)]` makes a field type of a newtype or of an enum of unit variants
//! (`#[olv(code = "O")]` is the stored value of a member).

#![deny(missing_docs)]

use proc_macro::TokenStream;
use quote::{quote, ToTokens};
use syn::{parse_macro_input, spanned::Spanned, Data, DeriveInput, Error, Fields, LitInt, LitStr, Path, Token};

/// Derives `oliviadb::schema::Node` (and with `#[olv(model)]`, `oliviadb::model::Node`) for an aggregate or child struct.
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

/// The cases of a `variant on` (docs: the class model): an enum whose variants have named fields, in a
/// struct as its `#[olv(variant)]` field. On a variant: `code = "P"` (the stored value of the member;
/// else the member's name), `name = "x"` (the member; else the variant's name in snake case). One
/// variant `#[olv(unknown)] Name(String)` takes a member the enum does not know. A field of a case is
/// marked as a field of a node and cannot be optional. Cases with the same fields share one block of the
/// schema's `variant on`.
#[proc_macro_derive(Variant, attributes(olv))]
pub fn variant(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand_variant(&input).unwrap_or_else(|e| e.to_compile_error()).into()
}

fn snake(name: &str) -> String {
    let mut out = String::new();
    for (i, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() && i > 0 {
            out.push('_');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

fn expand_variant(input: &DeriveInput) -> syn::Result<proc_macro2::TokenStream> {
    let ident = &input.ident;
    let Data::Enum(e) = &input.data else { return Err(Error::new(ident.span(), "Variant is for an enum of cases")) };
    let (mut cases, mut decode, mut encode, mut constants, mut names) = (vec![], vec![], vec![], vec![], vec![]);
    let mut unknown = None;
    let mut taken: std::collections::HashMap<String, String> = Default::default();
    for v in &e.variants {
        let id = &v.ident;
        let (mut member, mut code, mut is_unknown) = (snake(&id.to_string()), None, false);
        for a in v.attrs.iter().filter(|a| a.path().is_ident("olv")) {
            a.parse_nested_meta(|m| {
                match m.path.get_ident().map(|i| i.to_string()).unwrap_or_default().as_str() {
                    "code" => code = Some(m.value()?.parse::<LitStr>()?.value()),
                    "name" => member = m.value()?.parse::<LitStr>()?.value(),
                    "unknown" => is_unknown = true,
                    _ => return Err(m.error("a case takes `code`, `name` or `unknown`")),
                }
                Ok(())
            })?;
        }
        if is_unknown {
            if !matches!(&v.fields, Fields::Unnamed(f) if f.unnamed.len() == 1) || unknown.is_some() {
                return Err(Error::new(v.span(), "one variant `#[olv(unknown)] Name(String)`"));
            }
            unknown = Some(id);
            encode.push(quote!(#ident::#id(member) => member.clone()));
            continue;
        }
        let named: Vec<&syn::Field> = match &v.fields {
            Fields::Named(f) => f.named.iter().collect(),
            Fields::Unit => vec![],
            Fields::Unnamed(_) => return Err(Error::new(v.span(), "the fields of a case are named")),
        };
        let code = code.unwrap_or_else(|| member.clone());
        let (mut descs, mut reads, mut puts, mut idents) = (vec![], vec![], vec![], vec![]);
        for f in named {
            let fid = f.ident.as_ref().expect("named");
            let a = field_attrs(f)?;
            let name = a.name;
            if !a.field || a.key || a.children || a.version {
                return Err(Error::new(f.span(), format!("{name}: a field of a case is #[olv(field)]")));
            }
            if a.optional || option_inner(&f.ty).is_some() {
                return Err(Error::new(f.span(), format!("{name}: a field of a case cannot be optional")));
            }
            let of = &f.ty;
            let ty = match a.ty.or_else(|| infer(of).map(String::from)) {
                Some(t) => quote!(#t.to_string()),
                None => {
                    let why = format!("{name}: give its schema type, #[olv(field, ty = \"string(80)\")]");
                    quote!({
                        const _: () = assert!(<#of as ::oliviadb::model::Value>::SCHEMA.is_some(), #why);
                        <#of as ::oliviadb::model::Value>::SCHEMA.unwrap_or_default().to_string()
                    })
                }
            };
            let (n, pii, label, description, renamed) = (a.number, a.pii, a.label, a.description, a.renamed);
            descs.push(quote!(::oliviadb::schema::FieldDesc {
                number: #n, renamed_from: vec![#(#renamed.to_string()),*], name: #name.to_string(), ty: #ty, pii: #pii, label: #label, description: #description, optional: false
            }));
            reads.push(quote!(#fid: d.field::<#of>(#name)?));
            puts.push(quote!(out.insert(#name, ::oliviadb::model::Value::to_wire(#fid));));
            idents.push(fid);
            let c = constant(fid);
            match taken.insert(c.to_string(), of.to_token_stream().to_string()) {
                None => {
                    constants.push(quote!(pub const #c: ::oliviadb::model::CaseField<#of> = ::oliviadb::model::CaseField::new(#name);));
                    names.push(name.clone());
                }
                Some(other) if other == of.to_token_stream().to_string() => {}
                Some(_) => return Err(Error::new(f.span(), format!("{name}: a field of this name has another type in another case"))),
            }
        }
        cases.push(quote!(::oliviadb::schema::CaseDesc { member: #member.to_string(), code: #code.to_string(), fields: vec![#(#descs),*] }));
        if matches!(v.fields, Fields::Unit) {
            decode.push(quote!(#member => #ident::#id,));
            encode.push(quote!(#ident::#id => #member.to_string()));
        } else {
            decode.push(quote!(#member => #ident::#id { #(#reads),* },));
            encode.push(quote!(#ident::#id { #(#idents),* } => { #(#puts)* #member.to_string() }));
        }
    }
    if cases.is_empty() {
        return Err(Error::new(ident.span(), "an enum of cases has a case"));
    }
    let other = match unknown {
        Some(id) => quote!(other => #ident::#id(other.to_string()),),
        None => quote!(other => return Err(d.no_case(other)),),
    };
    Ok(quote! {
        #[allow(dead_code)]
        impl #ident {
            #(#constants)*
        }
        impl ::oliviadb::model::Variant for #ident {
            fn cases() -> Vec<::oliviadb::schema::CaseDesc> {
                vec![#(#cases),*]
            }
            fn decode(member: &str, d: &mut ::oliviadb::model::Decoder<'_>) -> ::oliviadb::Result<Self> {
                Ok(match member { #(#decode)* #other })
            }
            fn encode(&self, out: &mut ::std::collections::BTreeMap<&'static str, ::oliviadb::model::Json>) -> String {
                let _ = &out;
                match self { #(#encode),* }
            }
            fn field_names() -> Vec<&'static str> {
                vec![#(#names),*]
            }
        }
    })
}

/// The marks of one field.
struct FieldAttrs {
    name: String,
    seen: bool,
    key: bool,
    field: bool,
    desc: bool,
    optional: bool,
    children: bool,
    version: bool,
    variant: bool,
    number: u32,
    numbered: bool,
    ty: Option<String>,
    renamed: Vec<String>,
    pii: proc_macro2::TokenStream,
    label: proc_macro2::TokenStream,
    description: proc_macro2::TokenStream,
}

fn field_attrs(f: &syn::Field) -> syn::Result<FieldAttrs> {
    let id = f.ident.as_ref().expect("named");
    let mut a = FieldAttrs {
        name: id.to_string().trim_start_matches("r#").to_string(),
        seen: false,
        key: false,
        field: false,
        desc: false,
        optional: false,
        children: false,
        version: false,
        variant: false,
        number: 0,
        numbered: false,
        ty: None,
        renamed: vec![],
        pii: quote!(None),
        label: quote!(None),
        description: quote!(None),
    };
    for attr in f.attrs.iter().filter(|a| a.path().is_ident("olv")) {
        a.seen = true;
        attr.parse_nested_meta(|m| {
            let id = m.path.get_ident().map(|i| i.to_string()).unwrap_or_default();
            match id.as_str() {
                "key" => a.key = true,
                "desc" => a.desc = true,
                "optional" => a.optional = true,
                "children" => a.children = true,
                "version" => a.version = true,
                "variant" => a.variant = true,
                "name" => a.name = m.value()?.parse::<LitStr>()?.value(),
                "field" => a.field = true,
                "renamed_from" => a.renamed.push(m.value()?.parse::<LitStr>()?.value()),
                "ty" => a.ty = Some(m.value()?.parse::<LitStr>()?.value()),
                "pii" => {
                    a.pii = if m.input.peek(Token![=]) {
                        let c = m.value()?.parse::<LitStr>()?.value();
                        quote!(Some(#c.to_string()))
                    } else {
                        quote!(Some(String::new()))
                    }
                }
                "label" => {
                    let v = m.value()?.parse::<LitStr>()?.value();
                    a.label = quote!(Some(#v.to_string()));
                }
                "description" => {
                    let v = m.value()?.parse::<LitStr>()?.value();
                    a.description = quote!(Some(#v.to_string()));
                }
                _ => return Err(m.error("unknown olv attribute of a field")),
            }
            if (id == "field" || id == "variant") && m.input.peek(Token![=]) {
                let lit: LitInt = m.value()?.parse()?;
                a.number = lit.base10_parse()?;
                a.numbered = true;
            }
            Ok(())
        })?;
    }
    if a.numbered && a.number == 0 {
        return Err(Error::new(f.span(), format!("{}: field numbers start at 1", a.name)));
    }
    Ok(a)
}

/// Derives `oliviadb::model::Value` for a single-field newtype struct or a unit-variant enum.
///
/// On a newtype struct, an optional `#[olv(ty = "...")]` attribute declares its schema type (such as
/// `"string(60)"`, `"string(40 chars)"`, `"bytes(16)"`, `"decimal(12, 2)"`, `"uint8"`, `"int32"`):
/// - sets `Value::SCHEMA` so `#[derive(Node)]` fields infer the schema type automatically;
/// - validates the declared limit in `Value::from_wire`;
/// - generates validating `TryFrom` (and `FromStr` for strings, decimals, and integers) returning
///   `oliviadb::model::ValueError`.
///
/// Plain newtypes without `#[olv(ty = "...")]`, or newtypes marked `#[olv(ty = "...", no_try_from)]`,
/// emit no `TryFrom`/`FromStr` so user-written conversions never conflict.
#[proc_macro_derive(Value, attributes(olv))]
pub fn value(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand_value(&input).unwrap_or_else(|e| e.to_compile_error()).into()
}

enum ValueLimit {
    StrBytes(usize),
    StrChars(usize),
    Text,
    BytesExact(usize),
    Bytes,
    Decimal { precision: u32, scale: u32 },
    Int { lo: i128, hi: i128 },
    Other,
}

fn parse_value_type(raw: &str, span: proc_macro2::Span) -> syn::Result<ValueLimit> {
    let t = raw.trim();
    if t == "text" {
        return Ok(ValueLimit::Text);
    }
    if t == "bytes" {
        return Ok(ValueLimit::Bytes);
    }
    if matches!(t, "bool" | "float64" | "date" | "timestamp") {
        return Ok(ValueLimit::Other);
    }
    if let Some((lo, hi)) = match t {
        "int8" => Some((i128::from(i8::MIN), i128::from(i8::MAX))),
        "int16" => Some((i128::from(i16::MIN), i128::from(i16::MAX))),
        "int32" => Some((i128::from(i32::MIN), i128::from(i32::MAX))),
        "int64" => Some((i128::from(i64::MIN), i128::from(i64::MAX))),
        "uint8" => Some((0, i128::from(u8::MAX))),
        "uint16" => Some((0, i128::from(u16::MAX))),
        "uint32" => Some((0, i128::from(u32::MAX))),
        "uint64" => Some((0, i128::from(u64::MAX))),
        _ => None,
    } {
        return Ok(ValueLimit::Int { lo, hi });
    }
    if let Some(inner) = t.strip_prefix("string(").and_then(|s| s.strip_suffix(')')) {
        let head = inner.split(',').next().unwrap_or("").trim();
        if let Some(n_str) = head.strip_suffix(" chars") {
            let n: usize = n_str.trim().parse().map_err(|_| Error::new(span, format!("invalid string length in `{raw}`")))?;
            if n == 0 {
                return Err(Error::new(span, format!("string length must be positive in `{raw}`")));
            }
            return Ok(ValueLimit::StrChars(n));
        }
        let n: usize = head.parse().map_err(|_| Error::new(span, format!("invalid string length in `{raw}`")))?;
        if n == 0 {
            return Err(Error::new(span, format!("string length must be positive in `{raw}`")));
        }
        return Ok(ValueLimit::StrBytes(n));
    }
    if let Some(inner) = t.strip_prefix("bytes(").and_then(|s| s.strip_suffix(')')) {
        let head = inner.split(',').next().unwrap_or("").trim();
        let n: usize = head.parse().map_err(|_| Error::new(span, format!("invalid bytes length in `{raw}`")))?;
        if n == 0 {
            return Err(Error::new(span, format!("bytes length must be positive in `{raw}`")));
        }
        return Ok(ValueLimit::BytesExact(n));
    }
    if let Some(inner) = t.strip_prefix("decimal(").and_then(|s| s.strip_suffix(')')) {
        let mut parts = inner.split(',');
        let p_str = parts.next().map(str::trim).unwrap_or("");
        let s_str = parts.next().map(str::trim).unwrap_or("");
        if parts.next().is_some() {
            return Err(Error::new(span, format!("decimal takes (precision, scale) in `{raw}`")));
        }
        let precision: u32 = p_str.parse().map_err(|_| Error::new(span, format!("invalid decimal precision in `{raw}`")))?;
        let scale: u32 = s_str.parse().map_err(|_| Error::new(span, format!("invalid decimal scale in `{raw}`")))?;
        if precision == 0 || precision > 63 || scale > precision {
            return Err(Error::new(span, format!("decimal precision must be 1..=63 with 0 <= scale <= precision in `{raw}`")));
        }
        return Ok(ValueLimit::Decimal { precision, scale });
    }
    Err(Error::new(span, format!("unknown schema type `{raw}` in #[olv(ty = \"...\")]")))
}

fn expand_value(input: &DeriveInput) -> syn::Result<proc_macro2::TokenStream> {
    let ident = &input.ident;
    let wrong = || Error::new(ident.span(), "Value is for a newtype (one unnamed field) or an enum of unit variants");
    let mut struct_ty: Option<(String, proc_macro2::Span)> = None;
    let mut no_try_from = false;
    for a in input.attrs.iter().filter(|a| a.path().is_ident("olv")) {
        a.parse_nested_meta(|m| {
            let id = m.path.get_ident().map(|i| i.to_string()).unwrap_or_default();
            match id.as_str() {
                "ty" => {
                    let lit: LitStr = m.value()?.parse()?;
                    struct_ty = Some((lit.value(), lit.span()));
                }
                "no_try_from" => no_try_from = true,
                _ => return Err(m.error("a Value type takes `ty = \"...\"` and optional `no_try_from`")),
            }
            Ok(())
        })?;
    }
    let (g, t, w) = input.generics.split_for_impl();
    let (schema, from, to, extra) = match &input.data {
        Data::Struct(s) => {
            let Fields::Unnamed(f) = &s.fields else { return Err(wrong()) };
            if f.unnamed.len() != 1 {
                return Err(wrong());
            }
            let ty = &f.unnamed[0].ty;
            if let Some((ty_str, ty_span)) = struct_ty {
                let limit = parse_value_type(&ty_str, ty_span)?;
                let ty_name = ident.to_string();
                let check = match &limit {
                    ValueLimit::StrBytes(n) => quote!(::oliviadb::model::__check_str_bytes(&inner, #n, #ty_name)),
                    ValueLimit::StrChars(n) => quote!(::oliviadb::model::__check_str_chars(&inner, #n, #ty_name)),
                    ValueLimit::BytesExact(n) => quote!(::oliviadb::model::__check_bytes_len(&inner, #n, #ty_name)),
                    ValueLimit::Decimal { precision, scale } => {
                        quote!(::oliviadb::model::__check_decimal(&inner, #precision, #scale, #ty_name))
                    }
                    ValueLimit::Int { lo, hi } => {
                        quote!(::oliviadb::model::__check_int_range(::core::primitive::i128::from(inner), #lo, #hi, #ty_name))
                    }
                    ValueLimit::Text | ValueLimit::Bytes | ValueLimit::Other => {
                        quote!(::std::result::Result::<(), ::oliviadb::model::ValueError>::Ok(()))
                    }
                };
                let conversions = if no_try_from {
                    quote!()
                } else {
                    let try_from_inner = quote! {
                        impl #g ::core::convert::TryFrom<#ty> for #ident #t #w {
                            type Error = ::oliviadb::model::ValueError;
                            fn try_from(inner: #ty) -> ::std::result::Result<Self, Self::Error> {
                                #check?;
                                ::std::result::Result::Ok(Self(inner))
                            }
                        }
                    };
                    let secondary = match &limit {
                        ValueLimit::StrBytes(_) | ValueLimit::StrChars(_) | ValueLimit::Text => quote! {
                            impl #g ::core::convert::TryFrom<&str> for #ident #t #w {
                                type Error = ::oliviadb::model::ValueError;
                                fn try_from(s: &str) -> ::std::result::Result<Self, Self::Error> {
                                    <Self as ::core::convert::TryFrom<#ty>>::try_from(s.to_owned())
                                }
                            }
                            impl #g ::std::str::FromStr for #ident #t #w {
                                type Err = ::oliviadb::model::ValueError;
                                fn from_str(s: &str) -> ::std::result::Result<Self, Self::Err> {
                                    <Self as ::core::convert::TryFrom<&str>>::try_from(s)
                                }
                            }
                        },
                        ValueLimit::BytesExact(_) | ValueLimit::Bytes => quote! {
                            impl #g ::core::convert::TryFrom<&[u8]> for #ident #t #w {
                                type Error = ::oliviadb::model::ValueError;
                                fn try_from(b: &[u8]) -> ::std::result::Result<Self, Self::Error> {
                                    <Self as ::core::convert::TryFrom<#ty>>::try_from(b.to_vec())
                                }
                            }
                        },
                        ValueLimit::Decimal { .. } | ValueLimit::Int { .. } => quote! {
                            impl #g ::std::str::FromStr for #ident #t #w {
                                type Err = ::oliviadb::model::ValueError;
                                fn from_str(s: &str) -> ::std::result::Result<Self, Self::Err> {
                                    let inner = <#ty as ::std::str::FromStr>::from_str(s)
                                        .map_err(|e| ::oliviadb::model::ValueError::new(::std::format!("{}: {e}", #ty_name)))?;
                                    <Self as ::core::convert::TryFrom<#ty>>::try_from(inner)
                                }
                            }
                        },
                        ValueLimit::Other => quote!(),
                    };
                    quote! {
                        #try_from_inner
                        #secondary
                    }
                };
                (
                    quote!(Some(#ty_str)),
                    quote!({
                        let inner = <#ty as ::oliviadb::model::Value>::from_wire(v)?;
                        #check.map_err(|e| e.to_string())?;
                        ::std::result::Result::Ok(#ident(inner))
                    }),
                    quote!(::oliviadb::model::Value::to_wire(&self.0)),
                    conversions,
                )
            } else {
                if no_try_from {
                    return Err(Error::new(ident.span(), "`no_try_from` only applies together with `ty = \"...\"`"));
                }
                (
                    quote!(<#ty as ::oliviadb::model::Value>::SCHEMA),
                    quote!(<#ty as ::oliviadb::model::Value>::from_wire(v).map(#ident)),
                    quote!(::oliviadb::model::Value::to_wire(&self.0)),
                    quote!(),
                )
            }
        }
        Data::Enum(e) => {
            if struct_ty.is_some() || no_try_from {
                return Err(Error::new(ident.span(), "`ty` and `no_try_from` are for newtype structs, not enums"));
            }
            let (mut members, mut names, mut variants) = (vec![], vec![], vec![]);
            for v in &e.variants {
                if !matches!(v.fields, Fields::Unit) {
                    return Err(wrong());
                }
                let name = v.ident.to_string();
                let mut code = name.clone();
                for a in v.attrs.iter().filter(|a| a.path().is_ident("olv")) {
                    a.parse_nested_meta(|m| {
                        if !m.path.is_ident("code") {
                            return Err(m.error("unknown olv attribute of a member"));
                        }
                        code = m.value()?.parse::<LitStr>()?.value();
                        Ok(())
                    })?;
                }
                members.push(format!("{name} = \"{}\"", code.replace('\\', "\\\\").replace('"', "\\\"")));
                names.push(name);
                variants.push(&v.ident);
            }
            if variants.is_empty() {
                return Err(wrong());
            }
            let text = format!("enum {{ {} }}", members.join(", "));
            (
                quote!(Some(#text)),
                quote!(match v.as_str() {
                    #(Some(#names) => Ok(#ident::#variants),)*
                    _ => Err(format!("{v} is not a member of the enum")),
                }),
                quote!(::oliviadb::model::__string(match self { #(#ident::#variants => #names),* })),
                quote!(),
            )
        }
        Data::Union(_) => return Err(wrong()),
    };
    Ok(quote! {
        impl #g ::oliviadb::model::Value for #ident #t #w {
            const SCHEMA: Option<&'static str> = #schema;
            fn from_wire(v: &::oliviadb::model::Json) -> ::std::result::Result<Self, ::std::string::String> {
                #from
            }
            fn to_wire(&self) -> ::oliviadb::model::Json {
                #to
            }
        }
        #extra
    })
}

/// The `T` of `Children<T>`.
fn children_of(ty: &syn::Type) -> Option<&syn::Type> {
    let syn::Type::Path(p) = ty else { return None };
    let seg = p.path.segments.last()?;
    if seg.ident != "Children" {
        return None;
    }
    let syn::PathArguments::AngleBracketed(a) = &seg.arguments else { return None };
    match a.args.first()? {
        syn::GenericArgument::Type(t) => Some(t),
        _ => None,
    }
}

/// A field of the struct as the model sees it.
enum Member<'a> {
    Key(String, &'a syn::Ident, &'a syn::Type),
    Field(String, &'a syn::Ident, &'a syn::Type),
    Children(&'a syn::Ident, &'a syn::Type),
    Version(&'a syn::Ident),
    Variant(String, &'a syn::Ident, &'a syn::Type),
}

fn constant(ident: &syn::Ident) -> syn::Ident {
    let name = ident.to_string();
    syn::Ident::new(&name.trim_start_matches("r#").to_uppercase(), ident.span())
}

/// `impl Entity` and the constants; `source` is the projected type.
fn model_impl(
    ident: &syn::Ident,
    vis: &syn::Visibility,
    members: &[Member<'_>],
    conditions: &[(syn::Ident, String)],
    parent: Option<&Path>,
    source: Option<&Path>,
) -> syn::Result<proc_macro2::TokenStream> {
    let (mut consts, mut decode, mut encode, mut adopt) = (vec![], vec![], vec![], vec![]);
    let (mut key_names, mut key_types, mut fields, mut checks) = (vec![], vec![], vec![], vec![]);
    let mut taken = std::collections::HashMap::new();
    let (mut variant, mut case_names) = (quote!(None), vec![]);
    for m in members {
        let (field, constant_of) = match m {
            Member::Key(_, f, _) | Member::Field(_, f, _) | Member::Children(f, _) => (*f, Some(constant(f))),
            Member::Version(f) => (*f, None),
            Member::Variant(_, f, _) => (*f, Some(constant(f))),
        };
        if let Some(c) = &constant_of {
            if taken.insert(c.to_string(), ()).is_some() {
                return Err(Error::new(field.span(), format!("two members give the constant {c}")));
            }
        }
        let c = constant_of;
        match m {
            Member::Key(name, f, ty) => {
                consts.push(quote!(#vis const #c: ::oliviadb::model::KeyField<Self, #ty> = ::oliviadb::model::KeyField::new(#name);));
                decode.push(quote!(#f: d.key::<#ty>(#name)?));
                encode.push(quote!(out.insert(#name, ::oliviadb::model::Value::to_wire(&self.#f));));
                key_names.push(name.clone());
                key_types.push(*ty);
                if let Some(s) = source {
                    checks.push(quote!(const _: ::oliviadb::model::KeyField<#s, #ty> = <#s>::#c;));
                }
            }
            Member::Field(name, f, ty) => {
                consts.push(quote!(#vis const #c: ::oliviadb::model::Field<Self, #ty> = ::oliviadb::model::Field::new(#name);));
                decode.push(quote!(#f: d.field::<#ty>(#name)?));
                encode.push(quote!(out.insert(#name, ::oliviadb::model::Value::to_wire(&self.#f));));
                fields.push(quote!((#name, <#ty as ::oliviadb::model::Value>::OPTIONAL)));
                if let Some(s) = source {
                    checks.push(quote!(const _: ::oliviadb::model::Field<#s, #ty> = <#s>::#c;));
                }
            }
            Member::Children(f, child) => {
                consts.push(quote!(#vis const #c: ::oliviadb::model::Collection<Self, #child> = ::oliviadb::model::Collection::new();));
                decode.push(quote!(#f: d.children::<#child>()?));
                adopt.push(quote!(self.#f = old.#f;));
            }
            Member::Version(f) => decode.push(quote!(#f: d.version()?)),
            Member::Variant(name, f, ty) => {
                consts.push(quote!(#vis const #c: ::oliviadb::model::Field<Self, String> = ::oliviadb::model::Field::new(#name);));
                decode.push(quote!(#f: {
                    let member = d.field::<String>(#name)?;
                    <#ty as ::oliviadb::model::Variant>::decode(&member, d)?
                }));
                encode.push(quote!(
                    let member = ::oliviadb::model::Variant::encode(&self.#f, out);
                    out.insert(#name, ::oliviadb::model::__string(&member));
                ));
                fields.push(quote!((#name, false)));
                variant = quote!(Some((
                    #name,
                    <#ty as ::oliviadb::model::Variant>::cases().into_iter().map(|c| (c.member, c.fields.into_iter().map(|f| f.name).collect())).collect(),
                )));
                case_names.push(quote!(.chain(<#ty as ::oliviadb::model::Variant>::field_names().into_iter().map(|n| (n, false)))));
            }
        }
    }
    for (name, expr) in conditions {
        let c = constant(name);
        if taken.insert(c.to_string(), ()).is_some() {
            return Err(Error::new(name.span(), format!("a field and a condition give the constant {c}")));
        }
        let text = name.to_string();
        let after = expr.split_whitespace().next() == Some("after");
        consts.push(quote!(#vis const #c: ::oliviadb::model::Declared<Self> = ::oliviadb::model::Declared::new(#text, #after);));
    }
    let (key, model, me, kinds) = match source {
        Some(s) => (
            quote!(<#s as ::oliviadb::model::Entity>::Key),
            quote! {
                let source = <#s as ::oliviadb::model::Entity>::model();
                ::oliviadb::model::Model { path: source.path, keys: source.keys, fields: vec![#(#fields),*], variant: None }
            },
            quote!(#s),
            quote!(),
        ),
        None => {
            if key_types.is_empty() && parent.is_none() {
                return Err(Error::new(ident.span(), "a root of the model needs a key"));
            }
            // A child without a key is named by the server's ordinal; its key type is `()`.
            let key = match key_types.as_slice() {
                [one] => quote!(#one),
                many => quote!((#(#many,)*)),
            };
            let kind = match parent {
                Some(p) => quote!(impl ::oliviadb::model::Child for #ident { type Parent = #p; }),
                None => quote!(impl ::oliviadb::model::Root for #ident {}),
            };
            (
                key,
                quote! {
                    ::oliviadb::model::Model {
                        path: <Self as ::oliviadb::schema::Described>::describe().path(),
                        keys: vec![#(#key_names),*],
                        fields: [#(#fields),*].into_iter()#(#case_names)*.collect(),
                        variant: #variant,
                    }
                },
                quote!(Self),
                quote!(impl ::oliviadb::model::Writable for #ident {} #kind),
            )
        }
    };
    let adopt = (!adopt.is_empty()).then(|| quote!(fn adopt(&mut self, old: Self) { #(#adopt)* }));
    Ok(quote! {
        #(#checks)*
        #[allow(dead_code)]
        impl #ident {
            #(#consts)*
        }
        impl ::oliviadb::model::Entity for #ident {
            type Key = #key;
            type Source = #me;
            fn model() -> ::oliviadb::model::Model {
                static MODEL: ::std::sync::OnceLock<::oliviadb::model::Model> = ::std::sync::OnceLock::new();
                MODEL.get_or_init(|| { #model }).clone()
            }
            fn decode(d: &mut ::oliviadb::model::Decoder<'_>) -> ::oliviadb::Result<Self> {
                Ok(Self { #(#decode),* })
            }
            fn encode(&self, out: &mut ::std::collections::BTreeMap<&'static str, ::oliviadb::model::Json>) {
                #(#encode)*
            }
            #adopt
        }
        #kinds
    })
}

fn expand(input: &DeriveInput) -> syn::Result<proc_macro2::TokenStream> {
    let ident = &input.ident;
    let (mut name, mut root, mut subject, mut history) = (ident.to_string(), None::<String>, None::<String>, None::<String>);
    let (mut aggregate, mut child, mut ordered, mut duplicate, mut unique) = (false, false, false, false, false);
    let mut parent: Option<Path> = None;
    let mut removed: Vec<String> = vec![];
    let mut model = false;
    let mut projection: Option<Path> = None;
    let mut conditions: Vec<(syn::Ident, String)> = vec![];
    for a in input.attrs.iter().filter(|a| a.path().is_ident("olv")) {
        a.parse_nested_meta(|m| {
            let id = m.path.get_ident().map(|i| i.to_string()).unwrap_or_default();
            match id.as_str() {
                "aggregate" => aggregate = true,
                "child" => child = true,
                "ordered" => ordered = true,
                "model" => model = true,
                "projection" => projection = Some(m.value()?.parse()?),
                "condition" => m.parse_nested_meta(|c| {
                    let name = c.path.get_ident().cloned().ok_or_else(|| c.error("condition(name = \"EXPRESSION\")"))?;
                    conditions.push((name, c.value()?.parse::<LitStr>()?.value()));
                    Ok(())
                })?,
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
    if let Some(source) = &projection {
        if aggregate || child || model || !conditions.is_empty() {
            return Err(Error::new(ident.span(), "a projection has only `projection = Type`: it shows some fields of that node"));
        }
        let Data::Struct(s) = &input.data else { return Err(Error::new(ident.span(), "Node is for structs")) };
        let Fields::Named(named) = &s.fields else { return Err(Error::new(ident.span(), "Node needs named fields")) };
        let mut members = vec![];
        for f in &named.named {
            let id = f.ident.as_ref().expect("named");
            let mut wire = id.to_string().trim_start_matches("r#").to_string();
            let (mut key, mut version) = (false, false);
            for a in f.attrs.iter().filter(|a| a.path().is_ident("olv")) {
                a.parse_nested_meta(|m| {
                    match m.path.get_ident().map(|i| i.to_string()).unwrap_or_default().as_str() {
                        "key" => key = true,
                        "field" => {}
                        "version" => version = true,
                        "name" => wire = m.value()?.parse::<LitStr>()?.value(),
                        _ => return Err(m.error("a field of a projection takes only `key`, `field`, `version` and `name`")),
                    }
                    Ok(())
                })?;
            }
            members.push(if version {
                Member::Version(id)
            } else if key {
                Member::Key(wire, id, &f.ty)
            } else {
                Member::Field(wire, id, &f.ty)
            });
        }
        return model_impl(ident, &input.vis, &members, &[], None, Some(source));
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
    let mut members = vec![];
    let mut inferred = vec![];
    let mut variant = None;
    for f in &named.named {
        let id = f.ident.as_ref().expect("named");
        let attrs = field_attrs(f)?;
        let (mut optional, fname) = (attrs.optional, attrs.name);
        let (is_key, desc, is_field, seen) = (attrs.key, attrs.desc, attrs.field, attrs.seen);
        let (is_children, is_version) = (attrs.children, attrs.version);
        let (number, ty, renamed) = (attrs.number, attrs.ty, attrs.renamed);
        let (pii, label, description) = (attrs.pii, attrs.label, attrs.description);
        if !seen {
            return Err(Error::new(f.span(), format!("{fname}: add #[olv(key, ty = \"..\")] or #[olv(field)]")));
        }
        if is_children || is_version {
            if !model || is_key || is_field {
                return Err(Error::new(f.span(), format!("{fname}: `children` and `version` are alone on a field of a `model` struct")));
            }
            members.push(if is_version {
                Member::Version(id)
            } else {
                let child = children_of(&f.ty).ok_or_else(|| Error::new(f.ty.span(), format!("{fname}: #[olv(children)] is on a Children<T>")))?;
                Member::Children(id, child)
            });
            continue;
        }
        if attrs.variant {
            if is_key || is_field || variant.is_some() {
                return Err(Error::new(f.span(), format!("{fname}: one field is `variant`, and it is alone on it")));
            }
            if model {
                members.push(Member::Variant(fname.clone(), id, &f.ty));
            }
            variant = Some((fname, &f.ty, number));
            continue;
        }
        let inner = option_inner(&f.ty);
        optional |= inner.is_some();
        let ty = match ty.or_else(|| infer(inner.unwrap_or(&f.ty)).map(String::from)) {
            Some(t) => quote!(#t.to_string()),
            // A model type may say its own schema type (an enum of `derive(Value)`).
            None if model => {
                let of = &f.ty;
                let why = format!("{fname}: give its schema type, #[olv(.., ty = \"string(80)\")]");
                inferred.push(quote!(
                    const _: () = assert!(<#of as ::oliviadb::model::Value>::SCHEMA.is_some(), #why);
                ));
                quote!(<#of as ::oliviadb::model::Value>::SCHEMA.unwrap_or_default().to_string())
            }
            None => return Err(Error::new(f.span(), format!("{fname}: give its schema type, #[olv(.., ty = \"string(80)\")]"))),
        };
        if is_key == is_field {
            return Err(Error::new(f.span(), format!("{fname}: exactly one of `key` and `field`")));
        }
        if is_key && optional {
            return Err(Error::new(f.span(), format!("{fname}: a key part cannot be optional")));
        }
        members.push(if is_key { Member::Key(fname.clone(), id, &f.ty) } else { Member::Field(fname.clone(), id, &f.ty) });
        if is_key {
            keys.push(quote!(::oliviadb::schema::KeyPart { name: #fname.to_string(), ty: #ty, desc: #desc }));
        } else {
            let n = number;
            fields.push(quote!(::oliviadb::schema::FieldDesc {
                number: #n, renamed_from: vec![#(#renamed.to_string()),*], name: #fname.to_string(), ty: #ty, pii: #pii, label: #label, description: #description, optional: #optional
            }));
        }
    }
    let parent_type = parent.clone();
    let parent = match parent {
        Some(p) => quote!(Some(<#p as ::oliviadb::schema::Described>::describe)),
        None => quote!(None),
    };
    let opt = |o: &Option<String>| match o {
        Some(v) => quote!(Some(#v.to_string())),
        None => quote!(None),
    };
    let (root, subject, history) = (opt(&root), opt(&subject), opt(&history));
    let declared = (!conditions.is_empty()).then(|| {
        let (names, exprs): (Vec<String>, Vec<&String>) = conditions.iter().map(|(n, e)| (n.to_string(), e)).unzip();
        quote!(
            fn conditions() -> Vec<(String, String)> {
                vec![#((#names.to_string(), #exprs.to_string())),*]
            }
        )
    });
    let parent_type = parent_type.as_ref();
    let model = model.then(|| model_impl(ident, &input.vis, &members, &conditions, parent_type, None)).transpose()?;
    let variant = variant.map(|(name, ty, number)| {
        quote!(
            fn variant() -> Option<::oliviadb::schema::VariantDesc> {
                Some(::oliviadb::schema::VariantDesc { discriminator: #name.to_string(), number: #number, cases: <#ty as ::oliviadb::model::Variant>::cases() })
            }
        )
    });
    Ok(quote! {
        #(#inferred)*
        #model
        impl ::oliviadb::schema::Described for #ident {
            #declared
            #variant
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
