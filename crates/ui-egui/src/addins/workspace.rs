//! An add-in's workspace in the window: entered from the workspace menu like Design, Drawing or
//! Render. Drawn at once from the manifest's declaration; the add-in starts behind it and its
//! commands enable when it is ready.
use std::time::{Duration, Instant};

use craft_addin_host::craft_channel::workspace::{self as wire, Workspace, Zone as WireZone};
use serde_json::json;
use solidcraft_engine::panels::{WorkspaceId, Zone};

use crate::SolveApp;

pub(crate) struct Active {
    pub addin: String,
    pub id: String,
    pub decl: Workspace,
    pub previous: Option<(String, WorkspaceId)>,
    pub tab: usize,
    pub menu: Option<usize>,
}

pub(crate) fn host_id(addin: &str, ws: &str) -> String {
    format!("addin:{addin}/{ws}")
}

/// The panel layout's id for the workspace: layout ids are flat, so not the host id.
fn layout_id(addin: &str, ws: &str) -> String {
    format!("addin.{addin}.{ws}")
}

pub(crate) fn active_addin(app: &SolveApp) -> Option<&str> {
    app.addins.active.as_ref().map(|a| a.addin.as_str())
}

pub(crate) fn label(app: &SolveApp) -> Option<(String, String)> {
    app.addins.active.as_ref().map(|a| (a.decl.name.clone(), "prefs_plugins".to_owned()))
}

fn zone(z: WireZone) -> Zone {
    match z {
        WireZone::Left => Zone::Left,
        WireZone::Right => Zone::Right,
        WireZone::Bottom => Zone::Bottom,
    }
}

/// The declaration to draw: the running add-in's own answer, else its manifest's copy.
pub(crate) fn declaration(app: &SolveApp, addin: &str, ws: Option<&str>) -> Option<Workspace> {
    let live = app.addins.running.get(addin).map(|r| r.workspaces.clone()).filter(|w| !w.is_empty());
    let list = live.or_else(|| {
        super::installed(app).into_iter().find(|d| super::id_of(d) == Some(addin)).and_then(|d| d.manifest.as_ref().map(|m| m.workspaces.clone()))
    })?;
    list.into_iter().find(|w| ws.is_none_or(|id| w.id == id))
}

fn switch_layout(app: &mut SolveApp, workspace: &WorkspaceId) -> Result<(), String> {
    crate::panel_runtime::refresh_production(app).map_err(|e| e.to_string())?;
    app.panel_runtime
        .as_mut()
        .ok_or_else(|| tr!("addins.no_layout").to_owned())?
        .command_batch(&app.session, &[json!({"command":"layout.workspace.select","params":{"workspace":workspace}})])
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub(crate) fn enter(app: &mut SolveApp, id: &str) -> Result<(), String> {
    let chosen = Instant::now();
    let (addin, ws) = id.strip_prefix("addin:").and_then(|r| r.split_once('/')).ok_or_else(|| tr!("addins.unknown_workspace", id = id))?;
    let (addin, ws) = (addin.to_owned(), ws.to_owned());
    if app.addins.active.as_ref().is_some_and(|a| a.id == id) {
        return Ok(());
    }
    if app.tool.is_some() || app.dialog.is_some() || app.file_load.busy() {
        return Err(tr!("addins.finish_tool").to_owned());
    }
    if !super::usable(app, &addin) {
        return Err(tr!("addins.unavailable", addin = &addin));
    }
    let decl = declaration(app, &addin, Some(&ws)).ok_or_else(|| tr!("addins.no_such_workspace", addin = &addin, workspace = &ws))?;
    if let Some(reason) = crate::plugin_workspaces::leave_best_effort(app) {
        app.messages.push(&reason, true, crate::now_ms());
    }
    if app.panel_runtime.is_none() {
        crate::panel_runtime::ensure_production(app).map_err(|e| e.to_string())?;
    }
    let base = app
        .addins
        .base_layout
        .clone()
        .or_else(|| app.panel_runtime.as_ref().map(|i| i.runtime().layout().layout().clone()))
        .ok_or_else(|| tr!("addins.no_layout").to_owned())?;
    let panels: Vec<(String, Zone)> = decl.panels.iter().map(|p| (p.module.clone(), zone(p.zone))).collect();
    {
        let mut bridge = app.addins.bridge.0.borrow_mut();
        if bridge.sink.is_none() {
            bridge.sink = Some(app.ui_runtime.post());
        }
        for (module, _) in &panels {
            let view = bridge.views.entry(module.clone()).or_default();
            // A panel needs a title to be shown at all: the add-in's own arrives when it is ready.
            if view.title.is_empty() {
                view.title = decl.name.clone();
            }
            if view.described.is_none() {
                view.note = Some(tr!("addins.starting", name = &decl.name));
                view.restart = false;
            }
        }
        bridge.first_draw = None;
    }
    let integration = app.panel_runtime.as_mut().ok_or_else(|| tr!("addins.no_layout").to_owned())?;
    integration.register_addin_workspace(&layout_id(&addin, &ws), &panels, &app.addins.bridge, &base).map_err(|e| e.to_string())?;
    let previous = integration.runtime().layout().layout().workspace.clone();
    let old_tab = app.ui.tab.clone();
    let switching_from = app.addins.active.take();
    app.ui.tab = "ADDIN".into();
    let target = WorkspaceId::new(layout_id(&addin, &ws)).map_err(|e| e.to_string())?;
    if let Err(e) = switch_layout(app, &target) {
        app.ui.tab = old_tab;
        app.addins.active = switching_from;
        return Err(e);
    }
    // A layout remembered without the add-in's panels (they were unavailable when it was
    // saved) would leave the workspace bare: start again from its preset.
    if app.panel_runtime.as_ref().is_some_and(|i| i.runtime().layout().layout().instances.is_empty())
        && let Some(integration) = app.panel_runtime.as_mut()
    {
        let _ = integration.command_batch(&app.session, &[json!({"command":"layout.reset","params":{}})]);
    }
    let previous = match switching_from {
        Some(old) => {
            super::left(app, &old.addin, &old.decl.id);
            old.previous
        }
        None => {
            app.addins.base_layout = Some(base);
            Some((old_tab, previous))
        }
    };
    app.ui.ribbon_context = None;
    let cold = !app.addins.running.get(&addin).is_some_and(|r| r.stopped.is_none());
    app.addins.active = Some(Active { addin: addin.clone(), id: id.to_owned(), decl, previous, tab: 0, menu: None });
    app.addins.timing = Some(super::Timing::new(&addin, cold, chosen));
    super::entered(app, &addin, &ws);
    Ok(())
}

/// Leave whatever happens, so Design is always reachable.
pub(crate) fn leave_best_effort(app: &mut SolveApp) -> Option<String> {
    let active = app.addins.active.take()?;
    let reason: Option<String> = None;
    match &active.previous {
        Some((tab, layout)) => {
            app.ui.tab = tab.clone();
            if let Err(e) = switch_layout(app, layout) {
                // Tried again each frame until it takes, so the add-in's docks never stay.
                log::warn!("add-in workspace: layout not restored yet: {e}");
                app.addins.restore = Some((tab.clone(), layout.clone()));
            }
        }
        None => app.ui.tab = "MODEL".into(),
    }
    app.addins.base_layout = None;
    super::left(app, &active.addin, &active.decl.id);
    reason
}

/// The workspace's ribbon: its tabs, then the selected tab's groups. A command whose add-in is
/// still starting is shown but off, with the reason on hover.
pub(crate) fn ribbon(app: &mut SolveApp, ui: &mut egui::Ui, rect: egui::Rect, folded: bool) -> Option<bool> {
    use crate::ribbon;
    let active = app.addins.active.as_ref()?;
    let (addin, decl, selected_tab, menu) = (active.addin.clone(), active.decl.clone(), active.tab, active.menu);
    if let Some(t) = app.addins.timing.as_mut()
        && t.ribbon.is_none()
    {
        t.ribbon = Some(Instant::now());
    }
    let ready = super::ready(app, &addin);
    let starting_tip = tr!("addins.starting_tip", name = &decl.name);
    let t = solidcraft_theme::Tokens::get();
    let mut child = ui.new_child(egui::UiBuilder::new().id_salt("addin-workspace-ribbon").max_rect(rect));
    child.set_clip_rect(ui.clip_rect().intersect(rect));
    child.visuals_mut().selection.stroke.color = t.accent;
    let mut clicked = None;
    let mut tab = selected_tab.min(decl.ribbon.len().saturating_sub(1));
    // The tab row is Design's: the same pills, accent and room for the command search.
    let in_ribbon = !crate::toolbar::search_in_header(app);
    let search_width =
        if in_ribbon { crate::ui_kit::CommandSearch::closed_width(ui.ctx(), crate::keymap::display_for(app, "ui.palette").as_deref()) } else { 0.0 };
    let active_name = decl.ribbon.get(tab).map_or("", |r| r.name.as_str());
    let tabs = ribbon::Tabs {
        tabs: decl
            .ribbon
            .iter()
            .map(|r| ribbon::Tab { id: &r.name, label: &r.name, accent: crate::workspace::tab_accent(&t, ""), contextual: false, aliases: &[] })
            .collect(),
        active: active_name,
        add: None,
        menu_open_from: &|_| false,
        search_width,
        buttons: Vec::new(),
        floating: crate::ui_kit::Container::for_layout(app.ui.layout, crate::ui_kit::Surface::Panel).floating(),
        underline: None,
        handles: TAB_HANDLES,
    };
    let row = egui::Rect::from_min_max(rect.min, egui::pos2(rect.right(), rect.top() + ribbon::TAB_ROW_HEIGHT));
    let out = ribbon::tabs(&mut child, &tabs, row);
    if in_ribbon {
        ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique("sc_ribbon_search"), out.search));
    }
    for action in out.actions {
        if let ribbon::TabAction::Select { index, already } = action {
            clicked = Some(already);
            tab = index;
            ui.ctx().request_repaint();
        }
    }
    if let Some(a) = app.addins.active.as_mut() {
        a.tab = tab;
    }
    if folded {
        return clicked;
    }
    let Some(selected) = decl.ribbon.get(tab) else { return clicked };
    let labels = app.preferences.ribbon_labels;
    struct B {
        id: String,
        command: String,
        title: String,
        icon: String,
    }
    let built: Vec<(String, Vec<B>)> = selected
        .groups
        .iter()
        .map(|g| {
            let buttons = g
                .commands
                .iter()
                .map(|c| B {
                    id: format!("addin:{addin}:{}", c.command),
                    command: c.command.clone(),
                    title: c.title.clone(),
                    icon: if c.icon.is_empty() { crate::plugin_images::GENERIC.to_owned() } else { c.icon.clone() },
                })
                .collect();
            (g.name.clone(), buttons)
        })
        .collect();
    let keys: Vec<String> = (0..built.len()).map(|i| format!("addin:{addin}:{}:{tab}:{i}", decl.id)).collect();
    let open = menu.filter(|g| *g < built.len());
    let row = ribbon::Row {
        groups: built
            .iter()
            .zip(&keys)
            .enumerate()
            .map(|(index, ((name, buttons), key))| ribbon::Group {
                key,
                name,
                label: name,
                tip: name,
                buttons: buttons
                    .iter()
                    .map(|b| ribbon::Button {
                        id: &b.id,
                        run: &b.id,
                        label: &b.title,
                        name: &b.title,
                        icon: &b.icon,
                        size: if labels {
                            ribbon::ButtonSize { width: ribbon::button_width(ui.painter(), &b.title), min_width: ribbon::BUTTON_MIN_WIDTH }
                        } else {
                            ribbon::ButtonSize { width: 40.0, min_width: 40.0 }
                        },
                        planned: false,
                        enabled: ready,
                        pressed: false,
                        exit: false,
                        split: None,
                        app_paints: false,
                        covers: &[],
                    })
                    .collect(),
                cells: Vec::new(),
                commands: buttons.iter().map(|b| b.id.as_str()).collect(),
                icon: Some("prefs_plugins"),
                enabled: true,
                open: open == Some(index),
                running: None,
                more: buttons.iter().map(|b| crate::ui_kit::Item::action(&b.id, &b.title, &b.icon)).collect(),
            })
            .collect(),
        labels,
        small_icons: false,
        accent: crate::workspace::tab_accent(&t, &app.ui.tab),
        exit: false,
        reveal: None,
        more_tip: solidcraft_ui_text::tr_label("More toolbar panels"),
        handles: crate::toolbar::RIBBON_HANDLES,
    };
    let below = egui::Rect::from_min_max(egui::pos2(rect.left(), rect.top() + ribbon::TAB_ROW_HEIGHT), rect.max);
    let out = ribbon::show(&mut child, &row, below, &mut |_| None);
    starting_line(app, &child, below, &addin, &decl.name, ready);
    for drawn in &out.buttons {
        if let Some(b) = built.get(drawn.group).and_then(|(_, bs)| bs.get(drawn.index)) {
            crate::scenario::publish_target(&b.id, drawn.response.rect);
            let tip = if ready { b.title.clone() } else { starting_tip.clone() };
            let _ = drawn.response.clone().on_hover_text(tip);
        }
    }
    let command_of = |id: &str| built.iter().flat_map(|(_, bs)| bs).find(|b| b.id == id).map(|b| b.command.clone());
    let mut run = Vec::new();
    for picked in &out.menu_picked {
        run.extend(command_of(&picked.id));
    }
    let mut menu = menu;
    for action in &out.actions {
        match action {
            ribbon::Action::Run { id, .. } => run.extend(command_of(id)),
            ribbon::Action::Section { group } | ribbon::Action::Open { group } => menu = if menu == Some(*group) { None } else { Some(*group) },
            ribbon::Action::Menu { .. } | ribbon::Action::Drop { .. } => {}
        }
    }
    if let Some(a) = app.addins.active.as_mut() {
        a.menu = menu;
    }
    if ready {
        for command in run {
            super::run_command(app, &addin, &command);
            ui.ctx().request_repaint();
        }
    } else if !run.is_empty() {
        app.set_status(starting_tip, false);
    }
    clicked
}

/// Where an add-in workspace's tab row publishes its parts (`addin:tab:<name>` for scripts).
const TAB_HANDLES: crate::ribbon::TabHandles<'static> =
    crate::ribbon::TabHandles { tab: "addin:tab:", tab_rect: "addin:tab_rect:", add: "addin:add_tab", action: "addin:tab_action:" };

/// The notifications that tell the add-in its workspace opened or closed.
pub(crate) fn switch_note(ws: &str) -> wire::Switch {
    wire::Switch { id: ws.to_owned() }
}

/// Finishes a leave whose layout switch had to wait.
pub(crate) fn retry_restore(app: &mut SolveApp, ctx: &egui::Context) {
    // A layout saved while an add-in workspace was open (before the save kept the one the user
    // came from) must not come back without its add-in.
    if app.addins.active.is_none()
        && app.addins.restore.is_none()
        && app.panel_runtime.as_ref().is_some_and(|i| i.runtime().layout().layout().workspace.0.starts_with("addin."))
        && let Ok(classic) = WorkspaceId::new("solidcraft.classic")
    {
        app.addins.restore = Some(("MODEL".into(), classic));
    }
    let Some((_, layout)) = app.addins.restore.clone() else { return };
    if app.addins.active.is_some() || switch_layout(app, &layout).is_ok() {
        app.addins.restore = None;
    } else {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
}

/// How long a slow start's line stays up after the add-in is ready, so it can be read.
const STARTING_LINGER: Duration = Duration::from_millis(900);
/// Starts faster than this never show the line.
const STARTING_QUIET: Duration = Duration::from_millis(150);

/// "Starting <name>..." at the right of the ribbon while a slow start runs, then "<name> is
/// ready" for a moment. A fast start shows neither.
fn starting_line(app: &SolveApp, ui: &egui::Ui, rect: egui::Rect, addin: &str, name: &str, ready: bool) {
    let Some(t) = app.addins.timing.as_ref().filter(|t| t.addin == addin) else { return };
    let now = Instant::now();
    let text = match t.ready {
        None if now.duration_since(t.chosen) >= STARTING_QUIET => tr!("addins.starting", name = name),
        None => {
            ui.ctx().request_repaint_after(STARTING_QUIET);
            return;
        }
        Some(at) if at.duration_since(t.chosen) >= STARTING_QUIET && now.duration_since(at) < STARTING_LINGER => {
            tr!("addins.ready", name = name)
        }
        Some(_) => return,
    };
    let tokens = solidcraft_theme::Tokens::get();
    let colour = if ready { tokens.text_dim } else { tokens.accent };
    ui.painter().text(
        egui::pos2(rect.right() - 16.0, rect.center().y),
        egui::Align2::RIGHT_CENTER,
        text,
        egui::FontId::proportional(tokens.font_button),
        colour,
    );
    ui.ctx().request_repaint_after(Duration::from_millis(100));
}
