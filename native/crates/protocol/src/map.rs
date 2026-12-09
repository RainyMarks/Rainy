//! The file relations of the editor (`map.relations`): what a file imports, what imports it and the packages it uses.

use serde::{Deserialize, Serialize};

/// One related file entry returned by `map.relations`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct MapRelationFile {
    pub path: String,
    pub lines: u64,
    pub kind: String,
}

/// Response of `map.relations`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MapRelations {
    pub path: String,
    pub known: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default)]
    pub imports: Vec<MapRelationFile>,
    #[serde(default)]
    pub imported_by: Vec<MapRelationFile>,
    #[serde(default)]
    pub packages: Vec<String>,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn round_trips_map_relations() {
        let relations: MapRelations = serde_json::from_value(json!({
            "path": "src/main.rs",
            "known": true,
            "lines": 42,
            "language": "rust",
            "imports": [{ "path": "src/lib.rs", "lines": 100, "kind": "code" }],
            "importedBy": [],
            "packages": ["serde"]
        }))
        .unwrap();
        assert!(relations.known);
        assert_eq!(relations.imports.len(), 1);
    }
}
