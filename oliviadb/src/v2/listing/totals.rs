// SPDX-License-Identifier: Apache-2.0
//! Totals of a listing (spec `sdk-dsl.md` 3.5): `count`, `sum`, `min`, `max`, `avg` and `group_by` of the
//! version 2 handle, folded from the server's answers, one request per page (native-protocol.md 4.6, 4.7).

use super::{Listing, Query, Source};
use crate::dsl::{Conn, Date, Timestamp};
use crate::error::{Error, Result};
use crate::v2::{Decimal, Rounding, Version, Wire};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::marker::PhantomData;

/// The kind of a field: any stored field, which `group_by` takes.
#[derive(Debug, Clone, Copy)]
pub enum Grouped {}
/// A field with an order: `min` and `max` take it too.
#[derive(Debug, Clone, Copy)]
pub enum Ordered {}
/// An integer or decimal field: `sum` and `avg` take it too.
#[derive(Debug, Clone, Copy)]
pub enum Summed {}

/// A kind `min` and `max` take.
pub trait Orderable {}
impl Orderable for Ordered {}
impl Orderable for Summed {}

/// A field of the read type `R`, of values `T`, that the profile shows as stored (the generated
/// `...Fields`).
pub struct Field<R, T, K> {
    name: Cow<'static, str>,
    types: PhantomData<fn(R, K) -> T>,
}

/// A field `group_by` takes.
pub type GroupField<R, T> = Field<R, T, Grouped>;
/// A field `min`, `max` and `group_by` take.
pub type OrderField<R, T> = Field<R, T, Ordered>;
/// A field every total takes.
pub type SumField<R, T> = Field<R, T, Summed>;

impl<R, T, K> Field<R, T, K> {
    /// Used by generated code.
    pub fn new(name: &'static str) -> Self {
        Field { name: Cow::Borrowed(name), types: PhantomData }
    }

    fn cut<T2>(self, unit: &str) -> GroupField<R, T2> {
        Field { name: Cow::Owned(format!("{unit}({})", self.name)), types: PhantomData }
    }
}

/// A value that `year`, `month` and `day` can cut.
pub trait Dated {}
impl Dated for Date {}
impl Dated for Timestamp {}

/// The group key `year(field)`: the value cut to the first day of its year.
pub fn year<R, T: Dated, K>(f: Field<R, T, K>) -> GroupField<R, Date> {
    f.cut("year")
}
/// The group key `month(field)`.
pub fn month<R, T: Dated, K>(f: Field<R, T, K>) -> GroupField<R, Date> {
    f.cut("month")
}
/// The group key `day(field)`.
pub fn day<R, T: Dated, K>(f: Field<R, T, K>) -> GroupField<R, Date> {
    f.cut("day")
}

/// A key of `group_by`: any field of the read type.
pub trait Key<R> {
    /// The key as the request names it.
    fn name(&self) -> &str;
}
impl<R, T, K> Key<R> for Field<R, T, K> {
    fn name(&self) -> &str {
        &self.name
    }
}

/// The exact sum of a field: `i128` of an integer field, [`Decimal`] of a decimal one.
pub trait Amount: Sized {
    /// From the server's text.
    fn parse(text: &str) -> Option<Self>;
    /// `self + other`, or `None` when it does not fit.
    fn plus(&self, other: &Self) -> Option<Self>;
    /// The same number as a decimal.
    fn decimal(&self) -> Option<Decimal>;
}
impl Amount for i128 {
    fn parse(text: &str) -> Option<i128> {
        text.parse().ok()
    }
    fn plus(&self, other: &i128) -> Option<i128> {
        self.checked_add(*other)
    }
    fn decimal(&self) -> Option<Decimal> {
        Decimal::parse(&self.to_string()).ok()
    }
}
impl Amount for Decimal {
    fn parse(text: &str) -> Option<Decimal> {
        Decimal::parse(text).ok()
    }
    fn plus(&self, other: &Decimal) -> Option<Decimal> {
        self.try_add(other).ok()
    }
    fn decimal(&self) -> Option<Decimal> {
        Some(self.clone())
    }
}

/// A value type `sum` and `avg` take.
pub trait Summable {
    /// What their sum is.
    type Sum: Amount;
}
macro_rules! summable {
    ($($t:ty),*) => {$(impl Summable for $t { type Sum = i128; })*};
}
summable!(i8, i16, i32, i64, u8, u16, u32, u64);
impl Summable for Decimal {
    type Sum = Decimal;
}

/// One group of `group_by`; `S` is the type of its sum (`()` without one).
#[derive(Debug, Clone)]
pub struct Group<R, S = ()> {
    key: Map<String, Value>,
    /// How many items the group has.
    pub count: u64,
    /// The exact sum of the field given; `None` when no item of the group has a value.
    pub sum: Option<S>,
    read: PhantomData<fn(R)>,
}

impl<R, S> Group<R, S> {
    pub(crate) fn without_sum(self) -> Group<R> {
        Group { key: self.key, count: self.count, sum: None, read: PhantomData }
    }

    /// The group's value of a key it was made by; `None` for the items with no value.
    pub fn key<T: Wire, K>(&self, f: &Field<R, T, K>) -> Result<Option<T>> {
        let v = self.key.get(&*f.name).ok_or_else(|| Error::Config(format!("{} is not a key of this group", f.name)))?;
        if v.is_null() {
            return Ok(None);
        }
        T::from_wire(v).map(Some).map_err(|e| Error::Decode(e.0))
    }
}

/// Folds `f` over the answers of an aggregate over a whole listing, a request per page, in one state.
fn answers<T>(conn: &Conn, q: &Query<T>, extra: &[(&'static str, String)], f: &mut dyn FnMut(&Value) -> Result<()>) -> Result<()> {
    if let Some(why) = &q.refused {
        return Err(Error::Config(why.clone()));
    }
    if matches!(q.source, Source::Index { .. }) {
        return Err(Error::Config("the listing of an index has no totals: the server has no aggregate over an index".into()));
    }
    for (name, given) in [("limit", q.limit.is_some()), ("after", q.after.is_some()), ("descending", q.desc)] {
        if given {
            return Err(Error::Config(format!("a total is of the whole listing: it takes no {name}")));
        }
    }
    let mut pinned = q.as_of.clone();
    let mut pin = true;
    let mut after: Option<String> = None;
    loop {
        let mut params: Vec<(&'static str, String)> = vec![("limit", q.grant_limit.unwrap_or(1000).min(1000).to_string())];
        params.extend(extra.iter().cloned());
        for (name, value) in [("from", &q.from), ("to", &q.to), ("where", &q.where_), ("after", &after), ("as_of", &pinned)] {
            if let Some(v) = value {
                params.push((name, v.clone()));
            }
        }
        let v = match conn.v2_total(&q.path, &params) {
            Ok(v) => v,
            Err(e) if q.snapshot == Some(super::Snapshot::Any) && pin && q.as_of.is_none() && pinned.is_some() && e.refuses_as_of() => {
                pinned = None;
                pin = false;
                continue;
            }
            Err(e) => return Err(e),
        };
        f(&v)?;
        if pinned.is_none() && pin {
            pinned = Some(Version::from_json(&v["version"]).map_err(|e| Error::Decode(e.to_string()))?.to_string());
        }
        let Some(next) = v["next"].as_str() else { return Ok(()) };
        if after.as_deref() == Some(next) {
            return Err(Error::Decode("the total's next did not advance: stopped instead of reading the same page again".into()));
        }
        after = Some(next.to_string());
    }
}

fn number(v: &Value, what: &str) -> Result<u64> {
    v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).ok_or_else(|| Error::Decode(format!("{what}: {v} is not a count")))
}

/// Adds a page's sum (text) into `total`.
fn add<S: Amount>(total: &mut Option<S>, value: &Value, name: &str) -> Result<()> {
    let x = value.as_str().and_then(S::parse).ok_or_else(|| Error::Decode(format!("sum of {name}: {value} is not a sum")))?;
    *total = Some(match total.take() {
        None => x,
        Some(t) => t.plus(&x).ok_or_else(|| Error::Decode(format!("sum of {name}: the total does not fit")))?,
    });
    Ok(())
}

fn aggregate<'v>(v: &'v Value, op: &str, name: &str) -> Result<&'v Value> {
    v.get("aggregate").filter(|a| a.is_object()).ok_or_else(|| Error::Decode(format!("{op} of {name}: no aggregate in the answer")))
}

/// The names the request gives the keys.
pub(crate) fn names<'a, T>(keys: &[&'a dyn Key<T>]) -> Vec<&'a str> {
    keys.iter().map(|k| k.name()).collect()
}

pub(crate) fn count<T, B, C>(conn: &Conn, l: &Listing<T, B, C>) -> Result<u64> {
    let mut n = 0u64;
    answers(conn, &l.q, &[], &mut |v| {
        n += number(&v["count"], "count")?;
        Ok(())
    })?;
    Ok(n)
}

fn added<T, B, C, V: Summable>(conn: &Conn, l: &Listing<T, B, C>, name: &str) -> Result<(Option<V::Sum>, u64)> {
    let mut total: Option<V::Sum> = None;
    let mut values = 0u64;
    answers(conn, &l.q, &[("aggregate", format!("sum:{name}"))], &mut |v| {
        let a = aggregate(v, "sum", name)?;
        if !a["value"].is_null() {
            add(&mut total, &a["value"], name)?;
            values += number(&a["values"], "values")?;
        }
        Ok(())
    })?;
    Ok((total, values))
}

pub(crate) fn sum<T, B, C, V: Summable>(conn: &Conn, l: &Listing<T, B, C>, f: &SumField<T, V>) -> Result<Option<V::Sum>> {
    Ok(added::<T, B, C, V>(conn, l, &f.name)?.0)
}

pub(crate) fn avg<T, B, C, V: Summable>(conn: &Conn, l: &Listing<T, B, C>, f: &SumField<T, V>, scale: u32, mode: Rounding) -> Result<Option<Decimal>> {
    let (total, values) = added::<T, B, C, V>(conn, l, &f.name)?;
    let Some(total) = total else { return Ok(None) };
    let total = total.decimal().ok_or_else(|| Error::Decode(format!("avg of {}: the total does not fit", f.name)))?;
    match total.quotient(values, scale, mode) {
        Some(Ok(d)) => Ok(Some(d)),
        Some(Err(e)) => Err(Error::Config(e.to_string())),
        None => Err(Error::Config(format!("avg: {total} / {values} does not end at {scale} places"))),
    }
}

pub(crate) fn extreme<T, B, C, V: Wire + PartialOrd, K: Orderable>(conn: &Conn, l: &Listing<T, B, C>, f: &Field<T, V, K>, op: &str) -> Result<Option<V>> {
    let mut best: Option<V> = None;
    let least = op == "min";
    answers(conn, &l.q, &[("aggregate", format!("{op}:{}", f.name))], &mut |v| {
        let a = aggregate(v, op, &f.name)?;
        if !a["value"].is_null() {
            let x = V::from_wire(&a["value"]).map_err(|e| Error::Decode(e.0))?;
            if best.as_ref().is_none_or(|b| if least { x < *b } else { x > *b }) {
                best = Some(x);
            }
        }
        Ok(())
    })?;
    Ok(best)
}

pub(crate) fn groups<T, B, C, S: Amount>(conn: &Conn, l: &Listing<T, B, C>, names: &[&str], sum: Option<&str>) -> Result<Vec<Group<T, S>>> {
    let mut distinct = names.to_vec();
    distinct.sort_unstable();
    distinct.dedup();
    if !(1..=4).contains(&names.len()) || distinct.len() != names.len() {
        return Err(Error::Config(format!("group_by takes one to four different keys, not {names:?}")));
    }
    let mut params = vec![("group_by", names.join(","))];
    if let Some(f) = sum {
        params.push(("aggregate", format!("sum:{f}")));
    }
    let mut out: Vec<Group<T, S>> = vec![];
    let mut at = std::collections::HashMap::new();
    answers(conn, &l.q, &params, &mut |v| {
        let groups = v["groups"].as_array().ok_or_else(|| Error::Decode("group_by: no groups in the answer".into()))?;
        for g in groups {
            let key = g["key"].as_object().ok_or_else(|| Error::Decode("group_by: a group without a key".into()))?;
            let id = Value::Array(names.iter().map(|n| key.get(*n).cloned().unwrap_or(Value::Null)).collect()).to_string();
            let i = *at.entry(id).or_insert_with(|| {
                out.push(Group { key: key.clone(), count: 0, sum: None, read: PhantomData });
                out.len() - 1
            });
            out[i].count += number(&g["count"], "count")?;
            if let Some(f) = sum {
                if !g["aggregate"]["value"].is_null() {
                    add(&mut out[i].sum, &g["aggregate"]["value"], f)?;
                }
            }
        }
        Ok(())
    })?;
    Ok(out)
}
