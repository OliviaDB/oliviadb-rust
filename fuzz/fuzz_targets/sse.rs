// SPDX-License-Identifier: Apache-2.0
//! cargo-fuzz target: the server-sent event stream, fed in two chunks split where the first
//! byte says (a chunk boundary may fall inside a line or a UTF-8 sequence).
#![no_main]
libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    oliviadb::sse::fuzz_events(data);
});
