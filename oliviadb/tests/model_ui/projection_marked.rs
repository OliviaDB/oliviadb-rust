// SPDX-License-Identifier: Apache-2.0

#[derive(oliviadb::Node)]
#[olv(projection = Account, model)]
struct Balance {
    balance: i64,
}

fn main() {}
