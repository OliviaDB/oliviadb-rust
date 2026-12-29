// SPDX-License-Identifier: Apache-2.0

struct Money(i64);

#[derive(oliviadb::Node)]
#[olv(aggregate, model)]
struct Account {
    #[olv(key, ty = "string(12)")]
    number: String,
    #[olv(field, ty = "int64")]
    balance: Money,
}

fn main() {}
