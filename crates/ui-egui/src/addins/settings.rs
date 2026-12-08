//! The Add-ins preferences: what the user chose per add-in, kept in `addins.json` in the settings
//! folder, and the Preferences page that changes it.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use craft_addin_host::{Discovered, Status};
use serde::{Deserialize, Serialize};

use crate::SolveApp;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Policy {
    /// Started when its workspace opens, stopped a while after the user leaves it.
    #[default]
    WhenOpen,
    /// Started when its workspace first opens, then kept until SolidCraft closes.
    KeepRunning,
    /// Started with SolidCraft.
    AtStartup,
}

impl Policy {
    pub(crate) const ALL: [Policy; 3] = [Policy::WhenOpen, Policy::KeepRunning, Policy::AtStartup];
    pub(crate) fn label(self) -> &'static str {
        match self {
            Policy::WhenOpen => "When its workspace is open",
            Policy::KeepRunning => "Keep running while SolidCraft is open",
            Policy::AtStartup => "Start with SolidCraft",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct PerAddin {
    pub enabled: bool,
    pub in_dropdown: bool,
    pub policy: Policy,
    /// The folder in use when more than one version is installed.
    pub folder: Option<PathBuf>,
}

impl Default for PerAddin {
    fn default() -> Self {
        Self { enabled: true, in_dropdown: true, policy: Policy::WhenOpen, folder: None }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Settings {
    pub show_add_more: bool,
    /// How long an add-in stays running after the user leaves its workspace.
    pub idle_minutes: u32,
    /// Start add-ins as soon as the workspace menu opens.
    pub prewarm: bool,
    pub addins: BTreeMap<String, PerAddin>,
}

impl Default for Settings {
    fn default() -> Self {
        Self { show_add_more: true, idle_minutes: 5, prewarm: false, addins: BTreeMap::new() }
    }
}

impl Settings {
    pub(crate) fn of(&self, id: &str) -> PerAddin {
        self.addins.get(id).cloned().unwrap_or_default()
    }
    pub(crate) fn idle(&self) -> Duration {
        Duration::from_secs(u64::from(self.idle_minutes.clamp(0, 240)) * 60)
    }
}

/// `addins.json` beside the other settings (`SOLIDCRAFT_SETTINGS_DIR`), else beside the first
/// add-ins folder.
pub(crate) fn path(roots: &[PathBuf]) -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("SOLIDCRAFT_SETTINGS_DIR").map(PathBuf::from).filter(|d| d.is_absolute()) {
        return Some(dir.join("addins.json"));
    }
    roots.first().and_then(|r| r.parent()).map(|p| p.join("addins.json"))
}

pub(crate) fn load(path: Option<&Path>) -> Settings {
    path.and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub(crate) fn save(path: Option<&Path>, settings: &Settings) {
    let Some(path) = path else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(bytes) = serde_json::to_vec_pretty(settings)
        && let Err(e) = std::fs::write(path, bytes)
    {
        log::warn!("add-ins: settings not saved to {}: {e}", path.display());
    }
}

/// "1.10.2" > "1.9": numeric parts compared in order; text parts sort after numbers.
pub(crate) fn newer(a: &str, b: &str) -> bool {
    let parts = |v: &str| v.split(['.', '-', '+']).map(|p| p.parse::<u64>().map_err(|_| p.to_owned())).collect::<Vec<_>>();
    let (a, b) = (parts(a), parts(b));
    for (x, y) in a.iter().zip(&b) {
        match (x, y) {
            (Ok(x), Ok(y)) if x != y => return x > y,
            (Ok(_), Err(_)) => return true,
            (Err(_), Ok(_)) => return false,
            (Err(x), Err(y)) if x != y => return x > y,
            _ => {}
        }
    }
    a.len() > b.len()
}

fn version(d: &Discovered) -> &str {
    d.manifest.as_ref().map_or("", |m| m.version.as_str())
}

/// The Preferences page.
pub(crate) fn page(app: &mut SolveApp, ui: &mut egui::Ui) {
    super::ensure_scanned(app);
    let mut changed = false;
    let mut act: Option<Act> = None;
    crate::ui_kit::settings_page(ui, |ui| {
        let t = solidcraft_theme::Tokens::get();
        let labels = t.space_24 * 6.0 + t.space_6;
        crate::ui_kit::settings_heading(
            ui,
            "Add-ins",
            "Add-ins are separate Craft programs that add a full workspace to SolidCraft. They use no memory or processor time until their workspace opens.",
        );
        crate::ui_kit::settings_section(ui, "addins.general", "All add-ins", |ui| {
            let s = &mut app.addins.settings;
            changed |= crate::ui_kit::checkbox(ui, "Show \"Add more...\" in the workspace menu", &mut s.show_add_more).changed();
            changed |= crate::ui_kit::checkbox(ui, "Start add-ins when the workspace menu opens (faster first open)", &mut s.prewarm).changed();
            crate::ui_kit::settings_form(ui, labels, |ui| {
                crate::ui_kit::settings_row_help(
                    ui,
                    "Stop an idle add-in after",
                    "Minutes after you leave its workspace. A running solve keeps it going.",
                    |ui| {
                        let options = ["1 minute", "5 minutes", "15 minutes", "1 hour"];
                        let values = [1, 5, 15, 60];
                        let mut index = values.iter().position(|v| *v == app.addins.settings.idle_minutes).unwrap_or(1);
                        let r = crate::ui_kit::dropdown(ui, "addins.idle", &mut index, &options);
                        if values[index] != app.addins.settings.idle_minutes {
                            app.addins.settings.idle_minutes = values[index];
                            changed = true;
                        }
                        r
                    },
                );
            });
            ui.horizontal_wrapped(|ui| {
                crate::ui_kit::settings_inline_note(ui, "Installed in:");
                for root in &app.addins.roots {
                    ui.monospace(root.display().to_string());
                }
            });
            if crate::ui_kit::button(ui, "Check for updates", crate::ui_kit::Button::Normal).clicked() {
                act = Some(Act::Rescan);
            }
            if let Some(timing) = app.addins.timings.last() {
                crate::ui_kit::settings_inline_note(ui, &format!("Last workspace open: {timing}"));
            }
        });
        let ids: Vec<String> = super::installed(app).iter().filter_map(|d| d.manifest.as_ref().map(|m| m.id.clone())).collect();
        for id in ids {
            let Some(d) = super::installed(app).into_iter().find(|d| d.manifest.as_ref().is_some_and(|m| m.id == id)).cloned() else { continue };
            let Some(m) = d.manifest.clone() else { continue };
            let update = app
                .addins
                .found
                .iter()
                .filter(|o| o.dir != d.dir && o.manifest.as_ref().is_some_and(|om| om.id == id) && newer(version(o), &m.version))
                .max_by(|a, b| if newer(version(a), version(b)) { std::cmp::Ordering::Greater } else { std::cmp::Ordering::Less })
                .cloned();
            let running = app.addins.running.get(&id).is_some_and(|r| r.stopped.is_none());
            let starting = app.addins.starting.contains_key(&id);
            crate::ui_kit::settings_section(ui, &format!("addins.{id}"), &m.name, |ui| {
                let mut per = app.addins.settings.of(&id);
                let before = per.clone();
                let state = match (&d.status, running, starting) {
                    (Status::Blocked(f), _, _) => format!("Not available here: {}", f.message()),
                    (_, true, _) => "Running".to_owned(),
                    (_, _, true) => "Starting...".to_owned(),
                    _ => "Not running".to_owned(),
                };
                crate::ui_kit::settings_inline_note(ui, &format!("Version {} · {state}", m.version));
                if !m.description.is_empty() {
                    crate::ui_kit::settings_inline_note(ui, &m.description);
                }
                match &update {
                    Some(u) => {
                        ui.horizontal(|ui| {
                            crate::ui_kit::settings_inline_note(ui, &format!("Update available: version {}", version(u)));
                            if crate::ui_kit::button(ui, "Update now", crate::ui_kit::Button::Normal).clicked() {
                                act = Some(Act::Update(id.clone(), u.dir.clone()));
                            }
                        });
                    }
                    None => crate::ui_kit::settings_inline_note(ui, "Up to date."),
                }
                crate::ui_kit::checkbox(ui, "Enabled", &mut per.enabled);
                crate::ui_kit::checkbox(ui, "Show in the workspace menu", &mut per.in_dropdown);
                crate::ui_kit::settings_form(ui, labels, |ui| {
                    crate::ui_kit::settings_row_help(ui, "Run", "When the add-in's program runs.", |ui| {
                        let options: Vec<&str> = Policy::ALL.iter().map(|p| p.label()).collect();
                        let mut index = Policy::ALL.iter().position(|p| *p == per.policy).unwrap_or(0);
                        let r = crate::ui_kit::dropdown(ui, &format!("addins.{id}.policy"), &mut index, &options);
                        per.policy = Policy::ALL[index];
                        r
                    });
                });
                ui.horizontal(|ui| {
                    if running && crate::ui_kit::button(ui, "Stop now", crate::ui_kit::Button::Normal).clicked() {
                        act = Some(Act::Stop(id.clone()));
                    }
                    if !m.standalone.is_empty() && crate::ui_kit::button(ui, "Install the standalone app", crate::ui_kit::Button::Normal).clicked() {
                        act = Some(Act::Standalone(m.standalone.clone()));
                    }
                    let confirming = app.addins.confirm_uninstall.as_deref() == Some(id.as_str());
                    let label = if confirming { "Click again to uninstall" } else { "Uninstall..." };
                    if crate::ui_kit::button(ui, label, crate::ui_kit::Button::Normal).clicked() {
                        act = Some(if confirming { Act::Uninstall(id.clone(), d.dir.clone()) } else { Act::Confirm(id.clone()) });
                    }
                });
                if per != before {
                    app.addins.settings.addins.insert(id.clone(), per);
                    changed = true;
                }
            });
        }
        if let Some(note) = &app.addins.page_note {
            crate::ui_kit::settings_inline_note(ui, note);
        }
    });
    if changed {
        super::settings_changed(app);
    }
    match act {
        Some(Act::Rescan) => {
            super::rescan(&mut app.addins);
            let updates = app.addins.found.len();
            app.addins.page_note = Some(format!("Looked again: {updates} add-in folders found."));
        }
        Some(Act::Update(id, dir)) => {
            app.addins.settings.addins.entry(id.clone()).or_default().folder = Some(dir);
            super::stop(app, &id);
            super::settings_changed(app);
            app.addins.page_note = Some("Updated. The new version starts the next time its workspace opens.".into());
        }
        Some(Act::Stop(id)) => super::stop(app, &id),
        Some(Act::Standalone(url)) => ui.ctx().open_url(egui::OpenUrl::new_tab(url)),
        Some(Act::Confirm(id)) => app.addins.confirm_uninstall = Some(id),
        Some(Act::Uninstall(id, dir)) => {
            app.addins.confirm_uninstall = None;
            super::stop(app, &id);
            app.addins.page_note = Some(match uninstall(&dir) {
                Ok(to) => format!("Uninstalled. Its folder was moved to {}; move it back to reinstall.", to.display()),
                Err(e) => format!("Could not uninstall: {e}"),
            });
            super::rescan(&mut app.addins);
        }
        None => {}
    }
}

enum Act {
    Rescan,
    Update(String, PathBuf),
    Stop(String),
    Standalone(String),
    Confirm(String),
    Uninstall(String, PathBuf),
}

/// Moves the add-in's folder into `.removed` beside it: nothing is deleted.
fn uninstall(dir: &Path) -> std::io::Result<PathBuf> {
    let parent = dir.parent().ok_or_else(|| std::io::Error::other("no parent folder"))?;
    let name = dir.file_name().ok_or_else(|| std::io::Error::other("no folder name"))?;
    let removed = parent.join(".removed");
    std::fs::create_dir_all(&removed)?;
    let mut to = removed.join(name);
    let mut n = 1;
    while to.exists() {
        n += 1;
        to = removed.join(format!("{}-{n}", name.to_string_lossy()));
    }
    std::fs::rename(dir, &to)?;
    Ok(to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_and_settings() {
        assert!(newer("1.10.0", "1.9.3"));
        assert!(!newer("1.9.3", "1.10.0"));
        assert!(newer("0.11.0", "0.11"));
        assert!(!newer("0.11.0", "0.11.0"));
        let s: Settings = serde_json::from_str(r#"{"addins": {"fieldcraft": {"policy": "keep_running"}}}"#).unwrap();
        assert_eq!((s.idle_minutes, s.of("fieldcraft").policy, s.of("fieldcraft").enabled), (5, Policy::KeepRunning, true));
        assert_eq!(s.of("other"), PerAddin::default());
    }
}
