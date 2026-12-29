// SPDX-License-Identifier: Apache-2.0
#![allow(unused_imports)]
use oliviadb::model::{Children, Decimal, EntityDb, Tx};

#[derive(oliviadb::Node)]
#[olv(aggregate, model)]
struct Account {
    #[olv(key, ty = "string(12)")]
    number: String,
    #[olv(field, ty = "decimal(12,2)")]
    balance: Decimal,
    #[olv(field, ty = "string(8)")]
    status: String,
    #[olv(children)]
    postings: Children<Posting>,
}

#[derive(oliviadb::Node)]
#[olv(child, parent = Account, unique, model)]
struct Posting {
    #[olv(key, ty = "string(36)")]
    name: String,
    #[olv(field, ty = "decimal(12,2)")]
    amount: Decimal,
}

#[derive(oliviadb::Node)]
#[olv(aggregate, model)]
struct Card {
    #[olv(key, ty = "string(16)")]
    id: String,
}

#[derive(oliviadb::Node)]
#[olv(projection = Account)]
struct Balance {
    #[olv(field)]
    balance: Decimal,
}

fn f(tx: &mut Tx, db: &EntityDb) {
    let at = db.reference::<Card>("1");
    let _ = tx.increment(&at, Account::BALANCE, Decimal::from_i64(1));
}

fn main() {}
