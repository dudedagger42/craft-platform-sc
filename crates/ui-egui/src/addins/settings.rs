//! The Add-ins preferences: what the user chose per add-in, kept in `addins.json` in the settings
//! folder, and the Preferences page that changes it.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use craft_addin_host::{Discovered, Status};
use serde::{Deserialize, Serialize};

use crate::SolveApp;
use crate::ui_kit::BackingTooltipExt as _;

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
            Policy::WhenOpen => tr!("addins.policy.when_open"),
            Policy::KeepRunning => tr!("addins.policy.keep_running"),
            Policy::AtStartup => tr!("addins.policy.at_startup"),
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
    /// The "Developer add-ins" switch: lets an add-in that was not installed through the installer
    /// run (unpinned, unsigned) and pins it on its first launch. Off by default.
    pub developer_addins: bool,
    pub addins: BTreeMap<String, PerAddin>,
}

impl Default for Settings {
    fn default() -> Self {
        Self { show_add_more: true, idle_minutes: 5, prewarm: false, developer_addins: false, addins: BTreeMap::new() }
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

/// The Preferences page, laid out as the Plugins page is: heading, actions, search, then a card
/// per add-in from the same settings kit (its icon, name, version and description, the Enabled
/// switch, Show in folder and Update), with the add-in's own choices inside the card; the
/// options for all add-ins and the folder follow the list.
pub(crate) fn page(app: &mut SolveApp, ui: &mut egui::Ui) {
    super::ensure_scanned(app);
    let mut changed = false;
    let mut act: Option<Act> = None;
    crate::ui_kit::settings_page(ui, |ui| {
        let t = solidcraft_theme::Tokens::get();
        let labels = t.space_24 * 6.0 + t.space_6;
        crate::ui_kit::settings_heading(ui, tr!("prefs.addins"), tr!("addins.page_intro"));
        ui.horizontal_wrapped(|ui| {
            let check = crate::ui_kit::icon_label_button(ui, tr!("addins.check_updates"), "reload", true, false);
            crate::scenario::publish_target("prefs:addins:check", check.rect);
            if check.clicked() {
                act = Some(Act::Rescan);
            }
        });
        if let Some(note) = &app.addins.page_note {
            crate::ui_kit::text(ui, note, crate::ui_kit::Text::Hint("addins_note"));
        }
        ui.add_space(t.space_8);
        let searching = crate::ui_kit::settings_search::querying(ui);
        if !searching {
            crate::ui_kit::search_field(ui, ui.scope_id().with("addins_search"), &mut app.addins.query, tr!("addins.search"));
            ui.add_space(t.space_8);
        }
        let query = app.addins.query.trim().to_lowercase();
        let ids: Vec<String> = super::installed(app).iter().filter_map(|d| d.manifest.as_ref().map(|m| m.id.clone())).collect();
        crate::ui_kit::settings_list_section(ui, "addins_installed", tr!("addins.installed"), Some(&ids.len().to_string()), |ui| {
            if ids.is_empty() {
                crate::ui_kit::text(ui, tr!("addins.none_installed"), crate::ui_kit::Text::Hint("addins_empty"));
            }
            ui.spacing_mut().item_spacing.y = t.space_8;
            for id in &ids {
                let Some(d) = super::installed(app).into_iter().find(|d| d.manifest.as_ref().is_some_and(|m| &m.id == id)).cloned() else { continue };
                let Some(m) = d.manifest.clone() else { continue };
                let texts = [m.name.as_str(), m.id.as_str(), m.description.as_str(), m.version.as_str()];
                if !query.is_empty() && !texts.iter().any(|text| text.to_lowercase().contains(&query)) {
                    continue;
                }
                if searching && !crate::ui_kit::settings_search::shows_all(ui) && !crate::ui_kit::settings_search::texts_hit(ui, &texts) {
                    continue;
                }
                let (card_changed, card_act) = card(app, ui, &d, &m, labels);
                changed |= card_changed;
                act = act.take().or(card_act);
            }
        });
        ui.add_space(t.space_8);
        let s = &mut app.addins.settings;
        changed |= crate::ui_kit::checkbox(ui, tr!("addins.show_add_more"), &mut s.show_add_more).changed();
        changed |= crate::ui_kit::checkbox(ui, tr!("addins.prewarm"), &mut s.prewarm).changed();
        changed |= crate::ui_kit::checkbox(ui, tr!("addins.developer"), &mut s.developer_addins).changed();
        crate::ui_kit::settings_form(ui, labels, |ui| {
            crate::ui_kit::settings_row_help(ui, tr!("addins.idle"), tr!("addins.idle_help"), |ui| {
                let options = [tr!("addins.idle_1"), tr!("addins.idle_5"), tr!("addins.idle_15"), tr!("addins.idle_60")];
                let values = [1, 5, 15, 60];
                let mut index = values.iter().position(|v| *v == app.addins.settings.idle_minutes).unwrap_or(1);
                let r = crate::ui_kit::dropdown(ui, "addins.idle", &mut index, &options);
                if values[index] != app.addins.settings.idle_minutes {
                    app.addins.settings.idle_minutes = values[index];
                    changed = true;
                }
                r
            });
        });
        if let Some(timing) = app.addins.timings.last() {
            crate::ui_kit::text(ui, &tr!("addins.last_open", timing = timing), crate::ui_kit::Text::Hint("addins_timing"));
        }
        ui.add_space(t.space_8);
        if !searching && let Some(root) = app.addins.roots.first().cloned() {
            let all: Vec<String> = app.addins.roots.iter().map(|r| r.display().to_string()).collect();
            let button = crate::ui_kit::icon_label_button(ui, tr!("addins.show_folder"), "folder", true, false)
                .backing_on_hover_text(tr!("addins.installed_in_list", list = &all.join("; ")));
            crate::scenario::publish_target("prefs:addins:folder", button.rect);
            if button.clicked()
                && let Some(show) = &app.services.show_in_folder
            {
                show(&root.join("addin.json").display().to_string());
            }
        }
    });
    if changed {
        super::settings_changed(app);
    }
    match act {
        Some(Act::Rescan) => {
            super::rescan(&mut app.addins);
            let updates = app.addins.found.len();
            app.addins.page_note = Some(tr!("addins.rescanned", count = &updates.to_string()));
        }
        Some(Act::Update(id, dir)) => {
            app.addins.settings.addins.entry(id.clone()).or_default().folder = Some(dir);
            super::stop(app, &id);
            super::settings_changed(app);
            app.addins.page_note = Some(tr!("addins.updated").into());
        }
        Some(Act::Stop(id)) => super::stop(app, &id),
        Some(Act::ForgetPin(id)) => {
            super::stop(app, &id);
            super::forget_pin(app, &id);
            app.addins.page_note = Some(tr!("addins.pin_forgotten").into());
        }
        Some(Act::Standalone(url)) => ui.ctx().open_url(egui::OpenUrl::new_tab(url)),
        Some(Act::Folder(dir)) => {
            if let Some(show) = &app.services.show_in_folder {
                show(&dir.join(craft_addin_host::discovery::MANIFEST).display().to_string());
            }
        }
        Some(Act::Confirm(id)) => app.addins.confirm_uninstall = Some(id),
        Some(Act::Uninstall(id, dir)) => {
            app.addins.confirm_uninstall = None;
            super::stop(app, &id);
            app.addins.page_note = Some(match uninstall(&dir) {
                Ok(to) => tr!("addins.uninstalled", path = &to.display().to_string()),
                Err(e) => tr!("addins.uninstall_failed", error = &e.to_string()),
            });
            super::rescan(&mut app.addins);
        }
        None => {}
    }
}

/// What the add-in is doing, as the card's status chip.
fn state(app: &SolveApp, d: &Discovered, id: &str) -> (String, crate::ui_kit::SettingsBadgeTone) {
    use crate::ui_kit::SettingsBadgeTone as Tone;
    match &d.status {
        Status::Blocked(_) => (tr!("addins.state.not_available").to_owned(), Tone::Warning),
        _ if app.addins.running.get(id).is_some_and(|r| r.stopped.is_none()) => (tr!("addins.state.running").to_owned(), Tone::Success),
        _ if app.addins.starting.contains_key(id) => (tr!("addins.state.starting").to_owned(), Tone::Accent),
        _ => (tr!("addins.state.not_running").to_owned(), Tone::Neutral),
    }
}

/// One add-in's card: the Plugins page's card with the add-in's icon, and inside it its status,
/// where it shows, when it runs and its actions.
fn card(app: &mut SolveApp, ui: &mut egui::Ui, d: &Discovered, m: &craft_addin_host::Manifest, labels: f32) -> (bool, Option<Act>) {
    use crate::ui_kit;
    let id = m.id.clone();
    let update = app
        .addins
        .found
        .iter()
        .filter(|o| o.dir != d.dir && o.manifest.as_ref().is_some_and(|om| om.id == id) && newer(version(o), &m.version))
        .max_by(|a, b| if newer(version(a), version(b)) { std::cmp::Ordering::Greater } else { std::cmp::Ordering::Less })
        .cloned();
    let running = app.addins.running.get(&id).is_some_and(|r| r.stopped.is_none());
    let developer = app.addins.settings.developer_addins;
    let pinned = app.addins.pins.lock().is_ok_and(|p| p.get(&id).is_some());
    let (status, tone) = state(app, d, &id);
    let reason = match &d.status {
        Status::Blocked(f) => Some(f.message().to_owned()),
        Status::Available(_) if super::workspace::declaration(app, &id, None).is_none() => Some(tr!("addins.no_workspace", name = &m.name)),
        Status::Available(_) => None,
    };
    let logo = super::logo(app, &id);
    let confirming = app.addins.confirm_uninstall.as_deref() == Some(id.as_str());
    let mut per = app.addins.settings.of(&id);
    let before = per.clone();
    let mut on = per.enabled;
    let update_label = update.as_ref().map(|u| tr!("addins.update_to", version = version(u)));
    let card_labels = ui_kit::PluginCardLabels {
        show_in_folder: solidcraft_ui_text::tr_label("Show in folder"),
        enabled: tr!("addins.enabled"),
        update: update_label.as_deref(),
    };
    let mut act = None;
    let card = ui
        .push_id(("addin", &id), |ui| {
            ui_kit::settings_plugin_card_with_actions(
                ui,
                ui_kit::PluginCardContent {
                    key: &id,
                    name: &m.name,
                    version: &m.version,
                    description: &m.description,
                    icon: logo.map(ui_kit::Icon::Texture),
                },
                &mut on,
                &card_labels,
                |ui| {
                    let t = solidcraft_theme::Tokens::get();
                    ui.add_space(t.space_8);
                    ui.horizontal_wrapped(|ui| {
                        let chip = ui_kit::settings_state_badge(ui, &status, tone);
                        crate::scenario::publish_rect(&format!("prefs:addin:{id}:state"), chip.rect);
                        if let Some(reason) = &reason {
                            ui.label(egui::RichText::new(reason).size(t.font_small).color(t.text_dim));
                        }
                    });
                    ui_kit::checkbox(ui, tr!("addins.in_menu"), &mut per.in_dropdown);
                    ui_kit::settings_form(ui, labels, |ui| {
                        ui_kit::settings_row_help(ui, tr!("addins.run"), tr!("addins.run_help"), |ui| {
                            let options: Vec<&str> = Policy::ALL.iter().map(|p| p.label()).collect();
                            let mut index = Policy::ALL.iter().position(|p| *p == per.policy).unwrap_or(0);
                            let r = ui_kit::dropdown(ui, &format!("addins.{id}.policy"), &mut index, &options);
                            per.policy = Policy::ALL[index];
                            r
                        });
                    });
                    ui.add_space(t.space_8);
                    ui.horizontal_wrapped(|ui| {
                        let stop = ui_kit::icon_label_button(ui, tr!("addins.stop_now"), "stop", running, false);
                        crate::scenario::publish_target(&format!("prefs:addin:{id}:stop"), stop.rect);
                        if stop.clicked() {
                            act = Some(Act::Stop(id.clone()));
                        }
                        if developer && pinned {
                            let forget = ui_kit::icon_label_button(ui, tr!("addins.forget_pin"), "reload", true, false)
                                .backing_on_hover_text(tr!("addins.forget_pin_help"));
                            crate::scenario::publish_target(&format!("prefs:addin:{id}:forget_pin"), forget.rect);
                            if forget.clicked() {
                                act = Some(Act::ForgetPin(id.clone()));
                            }
                        }
                        if !m.standalone.is_empty() {
                            let app_button = ui_kit::icon_label_button(ui, tr!("addins.standalone"), "window_other", true, false);
                            crate::scenario::publish_target(&format!("prefs:addin:{id}:standalone"), app_button.rect);
                            if app_button.clicked() {
                                act = Some(Act::Standalone(m.standalone.clone()));
                            }
                        }
                        let label = if confirming { tr!("addins.uninstall_confirm") } else { tr!("addins.uninstall") };
                        let remove = ui_kit::icon_label_button(ui, label, "delete", true, confirming);
                        crate::scenario::publish_target(&format!("prefs:addin:{id}:uninstall"), remove.rect);
                        if remove.clicked() {
                            act = Some(if confirming { Act::Uninstall(id.clone(), d.dir.clone()) } else { Act::Confirm(id.clone()) });
                        }
                    });
                },
            )
        })
        .inner;
    let ((folder, check, update_button), ()) = card.inner;
    crate::scenario::publish_rect(&format!("prefs:addin:{id}:card"), card.response.rect);
    crate::scenario::publish_target(&format!("prefs:addin:{id}"), check.rect);
    crate::scenario::publish_target(&format!("prefs:addin:{id}:folder"), folder.rect);
    if folder.clicked() {
        act = Some(Act::Folder(d.dir.clone()));
    }
    if let (Some(button), Some(u)) = (update_button, &update) {
        crate::scenario::publish_target(&format!("prefs:addin:{id}:update"), button.rect);
        if button.clicked() {
            act = Some(Act::Update(id.clone(), u.dir.clone()));
        }
    }
    per.enabled = on;
    let changed = per != before;
    if changed {
        app.addins.settings.addins.insert(id, per);
    }
    (changed, act)
}

enum Act {
    Rescan,
    Update(String, PathBuf),
    Stop(String),
    /// Developer add-ins: drop the stored pin so the next launch pins what the folder holds now.
    ForgetPin(String),
    Standalone(String),
    Folder(PathBuf),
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
