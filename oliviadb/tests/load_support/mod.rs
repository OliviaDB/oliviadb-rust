// SPDX-License-Identifier: Apache-2.0
//! Stand-ins for the keys and drafts generated code writes, for the tests of many inserts and async forms.
#![allow(dead_code)]

use oliviadb::v2::db::{CanInsert, Draft, Fields, KeyType, NodeKey};
use oliviadb::v2::WireError;
use serde_json::{json, Map, Value};

pub const SCHEMA: &str = r#"schema load version 1

aggregate Customer {
  key id: string(8)
  1 name: string(40)

  child Account [no: string(8)] unique {
    1 balance: int64
  }
  child Entry [seq: uint64 auto per_parent] unique {
    1 balance: int64
  }
}

profile app for service "app" {
  idempotency keep 1h
  get Customer/{id}/**
  insert Customer
  insert Customer/{id}/Account
  insert Customer/{id}/Entry
}
"#;

#[derive(Clone)]
pub struct Customer(pub String);
impl NodeKey for Customer {
    fn tpath(&self) -> &'static str {
        "Customer"
    }
    fn to_wire(&self) -> Value {
        json!({"id": self.0})
    }
}
impl CanInsert for Customer {}

#[derive(Clone)]
pub struct Account(pub String);
impl NodeKey for Account {
    fn tpath(&self) -> &'static str {
        "Customer/Account"
    }
    fn to_wire(&self) -> Value {
        json!({"no": self.0})
    }
}
impl CanInsert for Account {}

pub struct Entry(pub u64);
impl NodeKey for Entry {
    fn tpath(&self) -> &'static str {
        "Customer/Entry"
    }
    fn to_wire(&self) -> Value {
        json!({"seq": self.0.to_string()})
    }
}
impl CanInsert for Entry {}
pub const ENTRY: KeyType<Entry> = KeyType::new("Customer/Entry", &["seq"]);

pub struct Balance(pub i64);
impl Fields for Balance {
    fn to_fields(&self) -> std::result::Result<Map<String, Value>, WireError> {
        Ok(Map::from_iter([("balance".to_string(), json!(self.0))]))
    }
}

pub struct NewAccount(pub i64);
impl Fields for NewAccount {
    fn to_fields(&self) -> std::result::Result<Map<String, Value>, WireError> {
        Balance(self.0).to_fields()
    }
}
impl Draft for NewAccount {
    type Key = Account;
}
pub struct NewEntry(pub i64);
impl Fields for NewEntry {
    fn to_fields(&self) -> std::result::Result<Map<String, Value>, WireError> {
        Balance(self.0).to_fields()
    }
}
impl Draft for NewEntry {
    type Key = Entry;
}
pub struct NewCustomer;
impl Fields for NewCustomer {
    fn to_fields(&self) -> std::result::Result<Map<String, Value>, WireError> {
        Ok(Map::from_iter([("name".to_string(), json!("n"))]))
    }
}
impl Draft for NewCustomer {
    type Key = Customer;
}
