//! `workspace@0` (draft): an add-in's full workspaces beside the host's own (Design, Drawing,
//! Render): their ribbon tabs of commands and the ui modules docked left, right or below.
//!
//! | method | kind | direction |
//! |---|---|---|
//! | `workspace.list` | request | host -> add-in: its workspaces |
//! | `workspace.enter` | notify | host -> add-in: the user switched to one |
//! | `workspace.leave` | notify | host -> add-in: the user left it |
//!
//! A ribbon button runs the add-in command it names through `addin-commands.run`.

use serde::{Deserialize, Serialize};

pub const NAME: &str = "workspace";
pub const MAJOR: u32 = 0;
pub const MINOR: u32 = 1;

pub const LIST: &str = "workspace.list";
pub const ENTER: &str = "workspace.enter";
pub const LEAVE: &str = "workspace.leave";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspaces {
    pub workspaces: Vec<Workspace>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: String,
    pub name: String,
    /// A host icon name; the host draws a generic icon for one it does not have.
    #[serde(default)]
    pub icon: String,
    pub ribbon: Vec<RibbonTab>,
    pub panels: Vec<Panel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RibbonTab {
    pub name: String,
    pub groups: Vec<RibbonGroup>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RibbonGroup {
    pub name: String,
    pub commands: Vec<RibbonCommand>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RibbonCommand {
    /// The add-in command it runs.
    pub command: String,
    pub title: String,
    #[serde(default)]
    pub icon: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Zone {
    Left,
    Right,
    Bottom,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Panel {
    /// A module from `ui.modules`.
    pub module: String,
    pub zone: Zone,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Switch {
    pub id: String,
}

impl Workspace {
    /// The declaration is usable: an id, at most 12 tabs of 16 groups of 24 commands, every
    /// panel one of `modules`.
    pub fn check(&self, modules: &[String]) -> Result<(), String> {
        let id_ok = !self.id.is_empty() && self.id.len() <= 32 && self.id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !id_ok {
            return Err(format!("workspace id {:?} is not lowercase letters, digits and hyphens", self.id));
        }
        if self.ribbon.len() > 12 || self.ribbon.iter().any(|t| t.groups.len() > 16 || t.groups.iter().any(|g| g.commands.len() > 24)) {
            return Err(format!("workspace `{}`: the ribbon is larger than 12 tabs of 16 groups of 24 commands", self.id));
        }
        if let Some(p) = self.panels.iter().find(|p| !modules.contains(&p.module)) {
            return Err(format!("workspace `{}` docks module `{}`, which the add-in does not declare", self.id, p.module));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws() -> Workspace {
        Workspace {
            id: "stress".into(),
            name: "FieldCraft".into(),
            icon: String::new(),
            ribbon: vec![RibbonTab {
                name: "Setup".into(),
                groups: vec![RibbonGroup {
                    name: "Loads".into(),
                    commands: vec![RibbonCommand { command: "force".into(), title: "Force".into(), icon: String::new() }],
                }],
            }],
            panels: vec![Panel { module: "fc.tree".into(), zone: Zone::Left }],
        }
    }

    #[test]
    fn declarations_are_checked() {
        let modules = vec!["fc.tree".to_owned()];
        assert_eq!(ws().check(&modules), Ok(()));
        assert!(ws().check(&[]).unwrap_err().contains("does not declare"));
        let mut bad = ws();
        bad.id = "Has Space".into();
        assert!(bad.check(&modules).unwrap_err().contains("lowercase"));
        let mut big = ws();
        big.ribbon = vec![big.ribbon[0].clone(); 13];
        assert!(big.check(&modules).unwrap_err().contains("larger"));
        let json = serde_json::to_value(ws()).unwrap();
        assert_eq!(json["panels"][0]["zone"], "left");
    }
}
