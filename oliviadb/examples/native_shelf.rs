// SPDX-License-Identifier: Apache-2.0
use oliviadb::native::{Native, TlsOptions};
use serde_json::json;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let addr = std::env::var("OLIVIADB_NATIVE_ADDR")?;
    let key = std::env::var("OLIVIADB_API_KEY")?;
    let native = if std::env::var("OLIVIADB_NATIVE_TLS").as_deref() == Ok("1") {
        let tls = TlsOptions { ca_file: std::env::var_os("OLIVIADB_CA_FILE").map(Into::into), server_name: None };
        Native::connect_tls(&addr, &tls, "token", &key)?
    } else {
        Native::connect_tcp(&addr, "token", &key)?
    };
    let path = format!("Shelf/ex{}", std::process::id());
    let (status, _) = native.write("POST", &path, &json!({"fields": {"label": "Workshop", "count": 2}}))?;
    assert_eq!(status, 201);
    let read = native.get(&path, &[])?.to_json(false)?;
    assert_eq!(read["fields"]["label"], "Workshop");
    assert_eq!(read["fields"]["count"], 2);
    native.write("DELETE", &path, &json!({}))?;
    println!("{}", read["path"]);
    Ok(())
}
