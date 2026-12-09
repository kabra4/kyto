//! `TargetSpec`: a CLI target split into file path and node-id suffix.

use std::path::PathBuf;

/// A parsed CLI target, splitting `path/to/test.py::Class::method[param]` into file path + optional selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetSpec {
    pub path: PathBuf,
    pub node_suffix: Option<String>,
}

impl TargetSpec {
    pub fn parse(raw: &str) -> Self {
        if let Some((path_part, rest)) = raw.split_once("::") {
            TargetSpec {
                path: PathBuf::from(path_part),
                node_suffix: Some(rest.to_string()),
            }
        } else {
            TargetSpec {
                path: PathBuf::from(raw),
                node_suffix: None,
            }
        }
    }
}
