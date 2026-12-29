// SPDX-License-Identifier: Apache-2.0
//! A result and a change record give the node's typed key (`sdk-dsl.md` 3.10): no code parses a path. The paths are
//! in the request form of the network API, percent-encoded, a twin as `~ordinal`.
use oliviadb::dsl::{Change, Op};
use oliviadb::v2::db::{KeyType, NodeKey, OpResult, Txn};
use oliviadb::v2::{Version, WireError};
use serde_json::{json, Value};

/// What the generator writes for a key, as far as reading one needs it.
#[derive(Debug, PartialEq)]
struct AccountKey {
    no: String,
}

impl AccountKey {
    const TYPE: KeyType<AccountKey> = KeyType::new("Customer/Account", &["no"]);
    fn from_wire(key: &Value) -> Result<Self, WireError> {
        Ok(AccountKey { no: key["no"].as_str().unwrap().into() })
    }
}

impl NodeKey for AccountKey {
    fn tpath(&self) -> &'static str {
        "Customer/Account"
    }
    fn to_wire(&self) -> Value {
        json!({"no": self.no})
    }
}

#[derive(Debug, PartialEq)]
struct NoteKey {
    ordinal: String,
}

impl NoteKey {
    const TYPE: KeyType<NoteKey> = KeyType::new("Customer/Note", &[]);
    fn from_wire(key: &Value) -> Result<Self, WireError> {
        Ok(NoteKey { ordinal: key["~"].as_str().unwrap().into() })
    }
}

fn result(path: Option<&str>) -> OpResult {
    OpResult { op: "insert".into(), path: path.map(String::from), values: None }
}

fn change(path: &str) -> Change<()> {
    Change {
        key: "k".into(),
        position: "p".into(),
        path: path.into(),
        type_: "Account".into(),
        op: Op::Replace,
        version: "7".parse().unwrap(),
        before: None,
        after: None,
        erased: false,
    }
}

#[test]
fn a_result_and_a_change_record_give_the_typed_key() {
    let account = result(Some("Customer/C%2F1/Account/A%2C1"));
    assert_eq!(account.node_key(AccountKey::TYPE, AccountKey::from_wire).unwrap(), AccountKey { no: "A,1".into() });
    let note = result(Some("Customer/C1/Note/~80ff"));
    assert_eq!(note.node_key(NoteKey::TYPE, NoteKey::from_wire).unwrap(), NoteKey { ordinal: "80ff".into() });
    assert_eq!(change("Customer/C1/Account/A2").node_key(AccountKey::TYPE, AccountKey::from_wire).unwrap(), AccountKey { no: "A2".into() });
    let other = account.node_key(NoteKey::TYPE, NoteKey::from_wire).unwrap_err();
    assert!(other.to_string().contains("Customer/Note"), "{other}");
    assert!(result(None).node_key(AccountKey::TYPE, AccountKey::from_wire).is_err());
    assert!(change("").node_key(AccountKey::TYPE, AccountKey::from_wire).is_err());
}

#[test]
fn last_step_is_the_place_of_the_step_just_made() {
    let mut t = Txn::default();
    assert!(t.last_step().is_err());
    let version: Version = "7".parse().unwrap();
    t.unchanged_since(&[&AccountKey { no: "A1".into() }], version).unwrap();
    assert_eq!(t.last_step().unwrap(), 0);
}
