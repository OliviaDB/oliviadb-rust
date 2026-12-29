// SPDX-License-Identifier: Apache-2.0
//! A key may be any text: written, replayed under its idempotency key, read, listed and referred
//! to. The expected value is the key itself.
#![cfg(all(feature = "derive", feature = "http"))]

mod model_support;

use model_support::{server_bin, ModelServer};
use oliviadb::model::{EntityDb, Ref, Tx, TxnOptions};
use oliviadb::schema::{Profile, Schema};
use oliviadb::v2::keytext::{decode_part, encode_part};
use oliviadb::{Error, Result};

#[derive(oliviadb::Node, Debug, Clone)]
#[olv(aggregate, model)]
struct Member {
    #[olv(key, ty = "string(40)")]
    id: String,
    #[olv(field, ty = "string(20)")]
    name: String,
}

#[derive(oliviadb::Node, Debug, Clone)]
#[olv(aggregate, model)]
struct Note {
    #[olv(key, ty = "string(8)")]
    id: String,
    #[olv(field, ty = "ref Member")]
    who: Ref<Member>,
}

fn schema() -> Schema {
    let mut profile = Profile::new("app").service("app");
    for line in ["idempotency keep 1d", "get Member/{id}", "list Member limit 1000", "insert Member", "get Note/{id}", "insert Note"] {
        profile = profile.line(line);
    }
    Schema::new("keys", 1).node::<Member>().node::<Note>().profile(profile)
}

fn keys() -> Vec<String> {
    let mut keys: Vec<String> = ["a:b", ":", "urn:isbn:1", "%3A", "100%", "a/b", "a b", " ", "é~", "a,b", "**", "+"].map(String::from).to_vec();
    let alphabet: Vec<char> = "aZ0:%/ ,~*+=?#&@$!'();[]-._\"\\|^`{}<>é€𝄞".chars().collect();
    let mut seed = 1975u64;
    let mut random = |n: usize| {
        seed = seed * 48271 % 2147483647;
        seed as usize % n
    };
    for _ in 0..40 {
        let length = 1 + random(10);
        keys.push((0..length).map(|_| alphabet[random(alphabet.len())]).collect());
    }
    keys.sort();
    keys.dedup();
    keys
}

#[test]
fn every_character_of_a_key_is_written_as_the_server_writes_it() {
    for c in (' '..='~').chain(['é', '€', '𝄞']) {
        let want = if c.is_ascii_alphanumeric() || "-._:".contains(c) { c.to_string() } else { c.to_string().bytes().map(|b| format!("%{b:02X}")).collect() };
        assert_eq!(encode_part(&c.to_string()), want);
        assert_eq!(decode_part(&want).unwrap(), c.to_string());
    }
    // What clients before 0.7.1 wrote for a colon.
    assert_eq!(decode_part("a%3Ab").unwrap(), "a:b");
}

#[test]
fn a_key_of_any_characters_is_written_replayed_read_listed_and_referred_to() {
    let Some(bin) = server_bin() else { return };
    let server = ModelServer::start(&bin, "keys", &schema().olv().unwrap());
    let db = EntityDb::open(server.client("k-rw"), &schema()).unwrap();
    let keys = keys();
    for (i, key) in keys.iter().enumerate() {
        let options = || TxnOptions::new().key(format!("k{i}"));
        let mut work = |tx: &mut Tx| -> Result<()> {
            tx.insert(&Member { id: key.clone(), name: "n".into() })?;
            Ok(())
        };
        db.run_txn_with(options(), &mut work).unwrap_or_else(|e| panic!("{key:?}: {e}"));
        let address = db.reference::<Member>(key.as_str());
        let again = db.run_txn_with(options(), &mut work);
        let Err(Error::AlreadyCommitted { result, .. }) = again else { panic!("{key:?}: {again:?}") };
        let seen: Vec<String> = result.receipts.iter().map(|r| r.address().path().to_string()).collect();
        assert_eq!(seen, [address.path().to_string()], "{key:?}");
        assert_eq!(&db.repository::<Member>().get(&address).unwrap().id, key);
        db.insert(&Note { id: format!("n{i}"), who: Ref::from(&address) }).unwrap();
        let note = db.reference::<Note>(format!("n{i}").as_str());
        let who = db.repository::<Note>().get(&note).unwrap_or_else(|e| panic!("{key:?}: {e}")).who.clone();
        assert_eq!(who, Ref::from(&address), "{key:?}");
        assert_eq!(&db.repository::<Member>().get(&who).unwrap().id, key);
    }
    let mut listed: Vec<String> = db.repository::<Member>().list().iter().map(|m| m.unwrap().id.clone()).collect();
    listed.sort();
    assert_eq!(listed, keys);
}
