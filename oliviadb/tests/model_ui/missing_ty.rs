// SPDX-License-Identifier: Apache-2.0

#[derive(oliviadb::Node)]
#[olv(aggregate, model)]
struct Account {
    #[olv(key, ty = "string(12)")]
    number: String,
    #[olv(field)]
    name: String,
}

fn main() {}
