//! Changing the workspace list in the global config, keeping the file's comments and
//! formatting (`toml_edit`).

use std::path::Path;

use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, value};

/// Adds `path` to `[[workspace]]` unless an entry with the same path is already there.
/// Returns the new file text.
pub(crate) fn add_workspace(text: &str, path: &str) -> Result<String, String> {
    let mut doc: DocumentMut = text
        .parse()
        .map_err(|e: toml_edit::TomlError| e.to_string())?;
    let list = workspaces_mut(&mut doc)?;
    let exists = list
        .iter()
        .any(|t| t.get("path").and_then(Item::as_str) == Some(path));
    if !exists {
        let mut table = Table::new();
        table.insert("path", value(path));
        list.push(table);
    }
    Ok(doc.to_string())
}

/// Removes every `[[workspace]]` entry for `path`. Returns the new text and whether
/// anything was removed.
pub(crate) fn remove_workspace(text: &str, path: &str) -> Result<(String, bool), String> {
    let mut doc: DocumentMut = text
        .parse()
        .map_err(|e: toml_edit::TomlError| e.to_string())?;
    let Some(item) = doc.get_mut("workspace") else {
        return Ok((doc.to_string(), false));
    };
    let list = item
        .as_array_of_tables_mut()
        .ok_or("`workspace` in the global config isn't a list of [[workspace]] tables")?;
    let before = list.len();
    list.retain(|t| t.get("path").and_then(Item::as_str) != Some(path));
    let removed = list.len() != before;
    if list.is_empty() {
        doc.remove("workspace");
    }
    Ok((doc.to_string(), removed))
}

fn workspaces_mut(doc: &mut DocumentMut) -> Result<&mut ArrayOfTables, String> {
    let item = doc
        .entry("workspace")
        .or_insert_with(|| Item::ArrayOfTables(ArrayOfTables::new()));
    item.as_array_of_tables_mut().ok_or_else(|| {
        "`workspace` in the global config isn't a list of [[workspace]] tables".to_string()
    })
}

/// Writes the global config atomically.
pub(crate) fn write(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adding_keeps_comments_and_skips_duplicates() {
        let original = "# my settings\n[model]\ndefault = \"x\" # pinned\n";
        let added = add_workspace(original, "/h/Projects").unwrap();
        assert!(added.starts_with("# my settings\n"));
        assert!(added.contains("default = \"x\" # pinned"));
        assert!(added.contains("[[workspace]]\npath = \"/h/Projects\""));
        assert_eq!(add_workspace(&added, "/h/Projects").unwrap(), added);
    }

    #[test]
    fn removing() {
        let text = add_workspace(&add_workspace("", "/a").unwrap(), "/b").unwrap();
        let (text, removed) = remove_workspace(&text, "/a").unwrap();
        assert!(removed);
        assert!(!text.contains("/a") && text.contains("/b"));
        let (text, removed) = remove_workspace(&text, "/b").unwrap();
        assert!(removed);
        assert!(!text.contains("workspace"));
        assert!(!remove_workspace(&text, "/b").unwrap().1);
    }

    #[test]
    fn a_wrongly_shaped_workspace_key_is_an_error() {
        assert!(add_workspace("workspace = 3\n", "/a").is_err());
    }
}
