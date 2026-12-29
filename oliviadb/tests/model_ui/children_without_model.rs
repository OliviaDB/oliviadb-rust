// SPDX-License-Identifier: Apache-2.0

#[derive(oliviadb::Node)]
#[olv(aggregate)]
struct Account {
    #[olv(key, ty = "string(12)")]
    number: String,
    #[olv(children)]
    postings: oliviadb::model::Children<u8>,
}

fn main() {}
