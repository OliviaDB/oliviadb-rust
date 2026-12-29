// SPDX-License-Identifier: Apache-2.0

#[derive(oliviadb::Node)]
#[olv(aggregate, model, condition(funds = "after funds >= 0"))]
struct Account {
    #[olv(key, ty = "string(12)")]
    number: String,
    #[olv(field)]
    funds: i64,
}

fn main() {}
