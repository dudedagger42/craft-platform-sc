//! `addin-commands@0` (draft): the add-in's own commands, listed in the host's catalog as
//! `<addin>.<name>`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const NAME: &str = "addin-commands";
pub const MAJOR: u32 = 0;
pub const MINOR: u32 = 1;

pub const LIST: &str = "addin-commands.list";
pub const RUN: &str = "addin-commands.run";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandSpec {
    pub name: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// JSON Schema of the parameters, for the catalog and agents.
    #[serde(default)]
    pub params: Value,
    /// Long work: the host shows progress and offers Stop.
    #[serde(default)]
    pub cancellable: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct List {
    pub commands: Vec<CommandSpec>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub name: String,
    #[serde(default)]
    pub params: Value,
}
