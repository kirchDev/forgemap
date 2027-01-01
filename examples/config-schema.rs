//! Regenerate with `cargo run --example config-schema > forgemap.schema.json`.
fn main() {
    let schema = zunder_config::schema::<forgemap::config::Config>();
    println!("{}", serde_json::to_string_pretty(&schema).unwrap());
}
