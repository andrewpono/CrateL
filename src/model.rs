//! Core data: tabs (settings) and the entries (shortcuts) inside them.
//!
//! A tab no longer stores its entry list in JSON — its content is a real
//! folder on disk (see `crate::entries`). Only the tab's own settings stay
//! here: name, view, sorting.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ViewMode {
    #[default]
    Icon,
    List,
}

/// How entries in a tab are sorted, like the "Sort by" menu in Windows
/// Explorer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SortMode {
    /// "size" was the old sort by size — removed (shortcut files are 1–3 KB
    /// each, so the order was arbitrary); tabs saved with it load as sorted
    /// by name.
    #[default]
    #[serde(alias = "size")]
    Name,
    /// Newest first. "modified" is the old name (sorting by modified date,
    /// which a copied shortcut keeps from the original).
    #[serde(alias = "modified")]
    Added,
    /// Most used first (the `uses` count from the entry metadata).
    Usage,
    /// Order set by hand by dragging (see `entries::reorder`).
    Manual,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tab {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub view: ViewMode,
    #[serde(default = "default_icon_size")]
    pub icon_size: u32,
    #[serde(default)]
    pub sort: SortMode,
}

fn default_icon_size() -> u32 {
    48
}

impl Tab {
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Tab {
            id: id.into(),
            name: name.into(),
            view: ViewMode::default(),
            icon_size: default_icon_size(),
            sort: SortMode::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SortMode;

    #[test]
    fn old_sort_names_still_load() {
        let load = |s: &str| serde_json::from_str::<SortMode>(s).unwrap();
        assert_eq!(load("\"size\""), SortMode::Name);
        assert_eq!(load("\"modified\""), SortMode::Added);
        assert_eq!(serde_json::to_string(&SortMode::Name).unwrap(), "\"name\"");
        assert_eq!(
            serde_json::to_string(&SortMode::Added).unwrap(),
            "\"added\""
        );
    }
}
