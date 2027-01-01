//! Native configuration and schema. The command keeps TOML writes opt-in
//! until the published transition period ends.
use super::*;
use schemars::{Schema, SchemaGenerator};

impl zunder_config::Config for Config {
    const FILES: &'static [&'static str] = &[
        "forgemap.config.toml",
        "forgemap.config.ts",
        "forgemap.config.mts",
        "forgemap.config.cts",
        "forgemap.config.js",
        "forgemap.config.mjs",
        "forgemap.config.cjs",
        "forgemap.config.json",
        "forgemap.config.yaml",
        "forgemap.config.yml",
    ];
    const ENV: &'static str = "FORGEMAP_CONFIG";
    const XDG_DIR: &'static str = "forgemap";
    // A layout can contain many separate checkouts.
    const SEARCH_ABOVE_ROOT: bool = true;

    type Trust = bool;

    fn trust(&self, _: Source, file: Option<&Path>, key: &[String]) -> bool {
        let Some(field) = key.first() else {
            return true;
        };
        if !matches!(field.as_str(), "allowUnsafeKeys" | "hooks") {
            return true;
        }
        file.is_some_and(|p| user_value_at(p, p, field))
    }

    fn valid(&self) -> bool {
        self.validate_forges().is_ok()
    }

    fn starter() -> Self {
        Self::default()
    }
}

/// A flag cannot turn a project file into a user file. Hook execution checks
/// the open file and directory again at the point of use.
pub(super) fn user_value_at(path: &Path, actual: &Path, field: &str) -> bool {
    let (Ok(dir), Some(parent)) = (global_dir(), path.parent()) else {
        return false;
    };
    if physical(&dir) != physical(parent)
        || !<Config as zunder_config::Config>::FILES
            .iter()
            .any(|name| path.file_name().is_some_and(|n| n == *name))
    {
        return false;
    }
    let mut options = fs::OpenOptions::new();
    platform::plain_options(options.read(true));
    let Ok(file) = options.open(actual) else {
        return false;
    };
    file.metadata().is_ok_and(|m| m.is_file())
        && (field == "allowUnsafeKeys"
            || (platform::file_exposed(&file).is_ok_and(|v| !v)
                && platform::dir_exposed(parent).is_ok_and(|v| !v)))
}

pub(super) fn name(toml: bool) -> &'static str {
    if toml {
        "forgemap.config.toml"
    } else {
        "forgemap.config.yaml"
    }
}

pub(super) fn t3_schema(_: &mut SchemaGenerator) -> Schema {
    schemars::json_schema!({"enum": ["auto", true, false], "default": "auto"})
}

/// Editor hints require concrete types. The transition reader also accepts
/// explicit nulls in some old files, but these have no TOML representation.
pub(super) fn object(schema: &mut Schema) {
    schema.insert("additionalProperties".into(), false.into());
    let Some(properties) = schema
        .as_object_mut()
        .and_then(|s| s.get_mut("properties"))
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    for field in properties.values_mut() {
        if let Some(types) = field["type"].as_array()
            && let [value, null] = types.as_slice()
            && null == "null"
        {
            field["type"] = value.clone();
        }
        if let Some(branches) = field["anyOf"].as_array()
            && let [reference, null] = branches.as_slice()
            && null["type"] == "null"
            && reference["$ref"].is_string()
        {
            let reference = reference["$ref"].clone();
            field.as_object_mut().unwrap().remove("anyOf");
            field["$ref"] = reference;
        }
    }
}

pub(super) fn schema(schema: &mut Schema) {
    object(schema);
    // Keep published fragment links for the two inlined aliases. The other
    // named definitions, including the site's forge list, come from derive.
    let properties = &schema.as_value()["properties"];
    let aliases = json!({
        "profile": properties["profiles"]["additionalProperties"],
        "protocol": properties["protocol"],
    });
    schema.insert("$defs".into(), aliases);
    schema
        .as_object_mut()
        .unwrap()
        .get_mut("properties")
        .unwrap()["$schema"] = json!({"type":"string"});
}

pub(super) fn render(value: &Value) -> Result<String> {
    Ok(format!(
        "#:schema https://github.com/kirchDev/forgemap/releases/latest/download/forgemap.schema.json\n{}",
        toml::to_string_pretty(value)?
    ))
}

pub(super) fn patch(original: &str, before: &Value, after: &Value) -> Result<String> {
    let mut doc = original.parse::<toml_edit::DocumentMut>()?;
    let next = toml_edit::ser::to_document(after)?;
    patch_table(doc.as_table_mut(), next.as_table(), before, after)?;
    Ok(doc.to_string())
}

fn patch_table(
    table: &mut dyn toml_edit::TableLike,
    next: &dyn toml_edit::TableLike,
    before: &Value,
    after: &Value,
) -> Result<()> {
    for name in before.as_object().context("Expected a mapping")?.keys() {
        if after.get(name).is_none() {
            table.remove(name);
        }
    }
    for (name, value) in after.as_object().context("Expected a mapping")? {
        if before.get(name) == Some(value) {
            continue;
        }
        let item = next.get(name).context("Not a TOML value")?;
        if let (Some(left), Some(right)) = (
            table
                .get_mut(name)
                .and_then(toml_edit::Item::as_table_like_mut),
            item.as_table_like(),
        ) {
            patch_table(left, right, &before[name], value)?;
        } else {
            let mut item = item.clone();
            if let (Some(old), Some(new)) = (
                table.get(name).and_then(toml_edit::Item::as_value),
                item.as_value_mut(),
            ) {
                *new.decor_mut() = old.decor().clone();
            }
            table.insert(name, item);
        }
    }
    Ok(())
}

#[test]
fn the_published_schema_matches_the_loader() {
    let published: Value = serde_json::from_str(include_str!("../forgemap.schema.json")).unwrap();
    let schema = zunder_config::schema::<Config>();
    for name in [
        "profile",
        "protocol",
        "forge",
        "worktrees",
        "namespace",
        "hook",
    ] {
        assert!(
            published["$defs"][name].is_object(),
            "missing #/$defs/{name}"
        );
    }
    assert!(published["$defs"]["forge"]["properties"]["type"]["enum"].is_array());
    assert_eq!(
        &published,
        schema.as_value(),
        "regenerate with cargo run --example config-schema"
    );
}
