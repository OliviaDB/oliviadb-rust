// SPDX-License-Identifier: Apache-2.0
//! A library that does not load says why, in the loader's words, and how to name the file
//! (OliviaDB/oliviadb#1176). Needs no library.

use oliviadb_dli::Library;

#[test]
fn the_message_keeps_the_loaders_reason_and_names_the_variable() {
    let Err(e) = Library::load_from("/nonexistent-dir/liboliviadb_dli.so") else { panic!("loaded") };
    let text = e.to_string();
    assert!(text.contains("/nonexistent-dir/liboliviadb_dli.so"), "{text}");
    assert!(text.contains("OLIVIADB_DLI_LIB"), "{text}");
    // dlopen(3) reports through dlerror(3); GetLastError() is "module could not be found".
    let reason = if cfg!(windows) { "os error" } else { "no such file" };
    assert!(text.to_lowercase().contains(reason), "{text}");
}
