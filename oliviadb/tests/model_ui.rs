// SPDX-License-Identifier: Apache-2.0
//! What the compiler says where a model is wrong (spec sdk-model.md 2, 7): the derive's messages and
//! the type errors are what a user of the model sees. The `.stderr` files are the stable toolchain's;
//! after a change of them that is meant, `TRYBUILD=overwrite` writes them again.
#![cfg(all(feature = "derive", feature = "http"))]

#[test]
fn what_the_compiler_refuses() {
    trybuild::TestCases::new().compile_fail("tests/model_ui/*.rs");
}
