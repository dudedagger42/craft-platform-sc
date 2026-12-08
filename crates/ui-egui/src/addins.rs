//! Craft add-ins (private trial spike, feature `addins`).
//!
//! An add-in is a separate program in a folder with an `addin.json`, found under
//! `SOLIDCRAFT_ADDINS` (a path list) or `<exe dir>/addins`. Platform and capability blocks are
//! decided from the manifest before anything starts, and shown in the workspace switcher. A
//! started add-in runs as a supervised child process over the Craft channel; its panels are
//! ui-intent modules whose trees it sends, drawn here by the kit's generic presenter. Input goes
//! back as intents, in order, without blocking the frame.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use craft_addin_host::craft_channel::commands::{self, CommandSpec};
use craft_addin_host::craft_channel::design::{self, FacePick};
use craft_addin_host::craft_channel::frame::Limits;
use craft_addin_host::craft_channel::message::core::{self, CapabilityVersion, Product};
use craft_addin_host::craft_channel::message::{Class, Failure};
use craft_addin_host::craft_channel::ui::{self as wire, ModuleDecl, Snapshot};
use craft_addin_host::{Discovered, HostInfo, Incoming, Pending, Status, Supervisor, discover};
use serde_json::{Value, json};

use crate::SolveApp;
use crate::ui_intent::{
    Act, ActKind, Described, Dimensions, Effect, Frame, Host, HostCaps, InputSource, InstanceEpoch, Intent, IntentSink, Module, ModuleId, Node,
    NodeId, NodeKind, Outcome, PointerPrecision, Role, Screen, Text, TextEntry, TextRole, ValueData,
};

const START_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(crate) struct State {
    scanned: bool,
    roots: Vec<PathBuf>,
    found: Vec<Discovered>,
    running: BTreeMap<String, Running>,
    window: Option<String>,
    manage: bool,
    presentation: crate::ui_kit::PresentationState,
    field: Option<Field>,
    generation: u64,
}

/// An add-in's result coloured on a body: one value per position of the mesh it was sent.
struct Field {
    body: String,
    mesh: Arc<solidcraft_engine::geom::Mesh>,
    values: Arc<Vec<f32>>,
    low: f64,
    high: f64,
    title: String,
    unit: String,
    generation: u64,
}

/// The meshes sent to add-ins, by body: the revision each was sent as, kept alive so a result
/// can be matched to the exact mesh it was computed on.
#[derive(Default)]
struct Sent {
    bodies: Vec<(String, u64, Arc<solidcraft_engine::geom::Mesh>)>,
    path: Option<String>,
    selection: Option<Vec<FacePick>>,
    next_revision: u64,
}

struct Running {
    sup: Supervisor,
    name: String,
    modules: Vec<(ModuleDecl, Arc<Mutex<Cache>>)>,
    commands: Vec<CommandSpec>,
    inflight: Vec<(String, Pending)>,
    seq: u64,
    stopped: Option<String>,
    sent: Sent,
    /// The intent that has been running longest, for Stop: (request id, since).
    busy: Option<(u64, std::time::Instant)>,
}

#[derive(Default)]
struct Cache {
    root: Option<Node>,
    seq: u64,
    epoch: u64,
    queue: Vec<Intent>,
    problem: Option<String>,
}

/// A module whose tree lives in an add-in process. Describe answers from the cache; handle
/// queues the intent for [`tick`] to send.
struct RemoteModule {
    id: ModuleId,
    cache: Arc<Mutex<Cache>>,
}

impl Module<SolveApp> for RemoteModule {
    fn id(&self) -> &ModuleId {
        &self.id
    }

    fn role(&self) -> Role {
        Role::ToolPanel
    }

    fn instance(&self) -> InstanceEpoch {
        InstanceEpoch { module: self.id.to_string(), instance: self.cache.lock().map(|c| c.epoch).unwrap_or(0) }
    }

    fn describe(&self, _cx: &SolveApp) -> Node {
        let cache = self.cache.lock().ok();
        if let Some(root) = cache.as_ref().and_then(|c| c.root.clone()) {
            return root;
        }
        let text = cache.and_then(|c| c.problem.clone()).unwrap_or_else(|| "Loading...".to_owned());
        Node { id: self.id.as_node_id().clone(), kind: NodeKind::Text { role: TextRole::Body, text: Text::User(text) }, hints: Default::default() }
    }

    fn handle(&mut self, _cx: &mut SolveApp, intent: Intent) -> Outcome {
        if let Ok(mut c) = self.cache.lock() {
            // The add-in answers a frame or more later. Until then the cached tree shows the value
            // the user set, or the presenter would reload its editor from the stale one.
            if let (Act::Set(data), Some(root)) = (&intent.act, c.root.as_mut()) {
                set_value(root, &intent.node, data);
            }
            c.queue.push(intent);
        }
        Outcome::default()
    }
}

fn set_value(node: &mut Node, id: &NodeId, data: &ValueData) -> bool {
    if node.id == *id {
        if let NodeKind::Value(v) = &mut node.kind {
            v.value = data.clone();
        }
        return true;
    }
    let children = match &mut node.kind {
        NodeKind::Group { children, .. }
        | NodeKind::FocusScope { children }
        | NodeKind::Modal { children, .. }
        | NodeKind::ActionSet { children, .. }
        | NodeKind::Menu { children, .. } => children,
        _ => return false,
    };
    children.iter_mut().any(|child| set_value(child, id, data))
}

/// Intents from the add-in window are dispatched here, outside the desktop module frame.
struct WindowHost;

impl Host for WindowHost {
    fn caps(&self) -> HostCaps {
        use ActKind::*;
        HostCaps {
            inputs: [InputSource::Mouse, InputSource::Keyboard].into(),
            hover: true,
            pointer_precision: PointerPrecision::Fine,
            text_entry: TextEntry::Cheap,
            producible: [Activate, Set, Select, Pick, Expand, Focus, Hover, Dismiss].into(),
            dimensions: Dimensions::Flat,
            screen: Screen::Desktop,
        }
    }
    fn present(&mut self, _frame: &Frame, _sink: &IntentSink) {}
    fn apply_effects(&mut self, _effects: &[(ModuleId, Effect)]) {}
}

fn host_info() -> HostInfo {
    let offer = |name: &str, major, minor| CapabilityVersion { name: name.into(), major, minor };
    HostInfo {
        product: Product { id: "solidcraft".into(), name: "SolidCraft".into(), version: env!("CARGO_PKG_VERSION").into() },
        platform: HostInfo::platform_here(),
        offers: vec![
            offer(core::NAME, core::MAJOR, core::MINOR),
            offer(wire::NAME, wire::MAJOR, wire::MINOR),
            offer(commands::NAME, commands::MAJOR, commands::MINOR),
            offer(design::DESIGN, design::MAJOR, design::MINOR),
            offer(design::VALUES, design::MAJOR, design::MINOR),
        ],
        limits: Limits::default(),
    }
}

fn roots() -> Vec<PathBuf> {
    if let Some(list) = std::env::var_os("SOLIDCRAFT_ADDINS") {
        return std::env::split_paths(&list).collect();
    }
    std::env::current_exe().ok().and_then(|exe| exe.parent().map(|dir| dir.join("addins"))).into_iter().collect()
}

fn rescan(state: &mut State) {
    state.roots = roots();
    state.found = discover(&state.roots, &HostInfo::platform_here(), &host_info().offers);
    state.scanned = true;
}

fn name_of(d: &Discovered) -> String {
    d.manifest.as_ref().map_or_else(|| d.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), |m| m.name.clone())
}

fn id_of(d: &Discovered) -> Option<&str> {
    d.manifest.as_ref().map(|m| m.id.as_str())
}

/// The add-ins as switcher entries, each enabled only when it can run here, then "Add more...".
pub(crate) fn switcher_items(app: &SolveApp) -> Vec<crate::ui_kit::Item> {
    let mut items: Vec<_> = app
        .addins
        .found
        .iter()
        .filter_map(|d| {
            let id = id_of(d)?;
            let mut item = crate::context_menu::act("ui.addins.open", &name_of(d), "").with(json!({ "addin": id }));
            if app.addins.window.as_deref() == Some(id) {
                item = item.key("current");
            }
            if let Status::Blocked(f) = &d.status {
                item = item.on(false);
                item.tip = Some(f.message().to_owned());
            }
            Some(item)
        })
        .collect();
    items.push(crate::context_menu::act("ui.addins.manage", "Add more...", ""));
    items
}

pub(crate) fn run(app: &mut SolveApp, action: &str, params: &Value) {
    match action {
        "ui.addins.manage" => {
            rescan(&mut app.addins);
            app.addins.manage = true;
        }
        "ui.addins.open" => {
            if let Some(id) = params.get("addin").and_then(Value::as_str) {
                open(app, id);
            }
        }
        _ => {}
    }
}

fn open(app: &mut SolveApp, id: &str) {
    if !app.addins.scanned {
        rescan(&mut app.addins);
    }
    let Some(found) = app.addins.found.iter().find(|d| id_of(d) == Some(id)).cloned() else { return };
    let spec = match &found.status {
        Status::Available(spec) => spec.clone(),
        Status::Blocked(f) => {
            app.set_status(f.message().to_owned(), false);
            return;
        }
    };
    let needs_start = app.addins.running.get_mut(id).is_none_or(|r| r.stopped.is_some() || r.sup.current().is_none_or(|p| !p.is_running()));
    if needs_start {
        let mut sup = Supervisor::new(spec, host_info());
        sup.timeout = START_TIMEOUT;
        let name = name_of(&found);
        match start(app, id, &name, sup) {
            Ok(running) => {
                app.addins.running.insert(id.to_owned(), running);
            }
            Err(f) => {
                app.set_status(format!("{name}: {}", f.message()), f.class() == Class::Defect);
                return;
            }
        }
    }
    app.addins.window = Some(id.to_owned());
}

fn start(app: &mut SolveApp, id: &str, name: &str, mut sup: Supervisor) -> Result<Running, Failure> {
    let process = sup.process()?;
    let modules: wire::Modules = serde_json::from_value(process.call(wire::MODULES, &json!({}), START_TIMEOUT)?)
        .map_err(|e| core::Code::Protocol.failure("The add-in's module list is malformed.").with_detail(e.to_string()))?;
    let commands = match process.call(commands::LIST, &json!({}), START_TIMEOUT) {
        Ok(v) => serde_json::from_value::<commands::List>(v).map(|l| l.commands).unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    let epoch = sup.generation;
    let mut placed = Vec::new();
    for decl in modules.modules {
        // Module ids are namespaced by add-in so one cannot take another's (or the host's) id.
        let owned = decl.id.strip_prefix(id).is_some_and(|rest| rest.starts_with('.'));
        let Ok(module_id) = ModuleId::new(decl.id.clone()) else { continue };
        if !owned {
            log::warn!("Add-in {id}: module {} is outside its namespace", decl.id);
            continue;
        }
        let cache = Arc::new(Mutex::new(Cache { epoch, ..Cache::default() }));
        app.ui_runtime.register(Box::new(RemoteModule { id: module_id, cache: cache.clone() }));
        placed.push((decl, cache));
    }
    let mut running = Running {
        sup,
        name: name.to_owned(),
        modules: placed,
        commands,
        inflight: Vec::new(),
        seq: 0,
        stopped: None,
        sent: Sent::default(),
        busy: None,
    };
    for (decl, _) in &running.modules {
        if let Some(p) = running.sup.current() {
            let pending = p.request(wire::DESCRIBE, &wire::Describe { module: decl.id.clone() });
            running.inflight.push((decl.id.clone(), pending));
        }
    }
    Ok(running)
}

fn accept(cache: &Arc<Mutex<Cache>>, snapshot: Snapshot) {
    let Ok(mut c) = cache.lock() else { return };
    if snapshot.seq < c.seq {
        return;
    }
    c.seq = snapshot.seq;
    let checked =
        wire::check_tree(&snapshot.module, &snapshot.root).and_then(|()| serde_json::from_value::<Node>(snapshot.root).map_err(|e| e.to_string()));
    match checked {
        Ok(node) => {
            c.root = Some(node);
            c.problem = None;
        }
        Err(e) => {
            c.root = None;
            c.problem = Some(format!("This panel could not be shown: {e}"));
        }
    }
}

fn wire_body(b: &solidcraft_engine::doc::ModelBody, mesh: &solidcraft_engine::geom::Mesh, revision: u64) -> Option<design::Body> {
    if mesh.triangles.len() > design::MAX_TRIANGLES || mesh.tri_face.len() != mesh.triangles.len() {
        return None;
    }
    let names = solidcraft_engine::doc::naming::face_names(b);
    let face_count = mesh.tri_face.iter().copied().max().map_or(0, |m| m as usize + 1).max(names.len());
    let faces =
        (0..face_count).map(|i| design::Face { name: names.get(i).cloned().unwrap_or_else(|| format!("face{i}")), plane_normal: None }).collect();
    let normals = if mesh.normals.len() == mesh.positions.len() {
        mesh.normals.iter().flat_map(|n| [n.x as f32, n.y as f32, n.z as f32]).collect()
    } else {
        vec![0.0; mesh.positions.len() * 3]
    };
    let body = design::Body {
        name: b.name.clone(),
        revision,
        positions: mesh.positions.iter().flat_map(|p| [p.x, p.y, p.z]).collect(),
        normals,
        triangles: mesh.triangles.iter().flatten().copied().collect(),
        tri_face: mesh.tri_face.clone(),
        faces,
    };
    body.check().ok().map(|()| body)
}

/// Sends the closed bodies and the face selection, each only when it changed.
fn sync_design(session: &solidcraft_engine::Session, running: &mut Running) {
    let Some(process) = running.sup.current() else { return };
    let st = crate::open_meshing::session_world(session);
    let shown: Vec<&solidcraft_engine::doc::ModelBody> = st.bodies.iter().filter(|b| b.is_closed()).take(16).collect();
    let meshes: Vec<_> = shown.iter().map(|b| b.mesh()).collect();
    let same = shown.len() == running.sent.bodies.len()
        && shown.iter().zip(&meshes).zip(&running.sent.bodies).all(|((b, m), (name, _, sent))| b.name == *name && Arc::ptr_eq(m, sent))
        && running.sent.path == session.path;
    if !same {
        let mut sent = Vec::new();
        let mut bodies = Vec::new();
        for (b, mesh) in shown.iter().zip(meshes) {
            let kept = running.sent.bodies.iter().find(|(name, _, m)| *name == b.name && Arc::ptr_eq(m, &mesh)).map(|(_, r, _)| *r);
            let revision = kept.unwrap_or_else(|| {
                running.sent.next_revision += 1;
                running.sent.next_revision
            });
            if let Some(body) = wire_body(b, &mesh, revision) {
                bodies.push(body);
                sent.push((b.name.clone(), revision, mesh));
            }
        }
        running.sent.bodies = sent;
        running.sent.path = session.path.clone();
        let _ = process.conn.notify(design::BODIES, &design::Bodies { path: session.path.clone(), bodies });
    }
    let faces: Vec<FacePick> = session
        .selection
        .iter()
        .filter_map(|s| match s {
            solidcraft_engine::Sel::Face { body, index, .. } => Some(FacePick { body: body.clone(), face: u32::try_from(*index).ok()? }),
            _ => None,
        })
        .collect();
    if running.sent.selection.as_ref() != Some(&faces) {
        let _ = process.conn.notify(design::SELECTION, &design::Selection { faces: faces.clone() });
        running.sent.selection = Some(faces);
    }
}

/// What a body is coloured by, while an add-in's result for its current mesh is shown.
pub(crate) fn field_of(app: &SolveApp, b: &solidcraft_engine::doc::ModelBody) -> Option<(Arc<solidcraft_engine::geom::Mesh>, Arc<Vec<f32>>)> {
    let f = app.addins.field.as_ref()?;
    (f.body == b.name && Arc::ptr_eq(&f.mesh, &b.mesh())).then(|| (f.mesh.clone(), f.values.clone()))
}

/// Changes whenever the shown result does; 0 while none is shown.
pub(crate) fn field_generation(app: &SolveApp) -> u64 {
    app.addins.field.as_ref().map_or(0, |f| f.generation)
}

pub(crate) fn field_mode(app: &SolveApp) -> Option<solidcraft_viewport::AnalysisMode> {
    let f = app.addins.field.as_ref()?;
    Some(solidcraft_viewport::AnalysisMode::Values { low: f.low, high: f.high })
}

/// Pumps every running add-in: design changes out, notifications in, queued intents, finished
/// requests.
pub(crate) fn tick(app: &mut SolveApp, ctx: &egui::Context) {
    let mut messages = Vec::new();
    let mut field: Option<Option<Field>> = None;
    for running in app.addins.running.values_mut() {
        if running.stopped.is_none() {
            sync_design(&app.session, running);
        }
        let Some(process) = running.sup.current() else { continue };
        while let Ok(incoming) = process.incoming.try_recv() {
            match incoming {
                Incoming::Notify { method, params } if method == design::SHOW => {
                    let Ok(show) = serde_json::from_value::<design::Show>(params) else { continue };
                    let mesh = running.sent.bodies.iter().find(|(n, r, _)| *n == show.body && *r == show.revision).map(|(_, _, m)| m.clone());
                    if let Some(mesh) = mesh.filter(|m| m.positions.len() == show.values.len())
                        && show.low.is_finite()
                        && show.high.is_finite()
                        && show.low < show.high
                    {
                        app.addins.generation += 1;
                        field = Some(Some(Field {
                            body: show.body,
                            mesh,
                            values: Arc::new(show.values.iter().map(|v| v.unwrap_or(f32::NAN)).collect()),
                            low: show.low,
                            high: show.high,
                            title: show.title,
                            unit: show.unit,
                            generation: app.addins.generation,
                        }));
                    }
                }
                Incoming::Notify { method, .. } if method == design::CLEAR => field = Some(None),
                Incoming::Notify { method, params } if method == wire::SNAPSHOT => {
                    if let Ok(s) = serde_json::from_value::<Snapshot>(params)
                        && let Some((_, cache)) = running.modules.iter().find(|(d, _)| d.id == s.module)
                    {
                        accept(cache, s);
                    }
                }
                Incoming::Notify { method, params } if method == core::LOG => {
                    log::info!("{}: {}", running.name, params.get("message").and_then(Value::as_str).unwrap_or_default());
                }
                Incoming::Notify { .. } => {}
                Incoming::Closed { reason } => {
                    let text = reason.unwrap_or_else(|| "it exited".into());
                    running.stopped = Some(format!("{} stopped: {text}", running.name));
                }
            }
        }
        for (decl, cache) in &running.modules {
            let queued = cache.lock().map(|mut c| std::mem::take(&mut c.queue)).unwrap_or_default();
            for intent in queued {
                running.seq += 1;
                let wire_intent = wire::Intent {
                    module: decl.id.clone(),
                    instance: intent.instance.instance,
                    seq: running.seq,
                    node: intent.node.to_string(),
                    act: serde_json::to_value(&intent.act).unwrap_or(Value::Null),
                    phase: serde_json::to_value(intent.phase).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default(),
                };
                let pending = process.request(wire::INTENT, &wire_intent);
                if running.busy.is_none() {
                    running.busy = Some((pending.id, std::time::Instant::now()));
                }
                running.inflight.push((decl.id.clone(), pending));
            }
        }
        let mut still = Vec::new();
        for (module, pending) in running.inflight.drain(..) {
            let Some(result) = pending.try_take() else {
                still.push((module, pending));
                continue;
            };
            let Some((_, cache)) = running.modules.iter().find(|(d, _)| d.id == module) else { continue };
            match result {
                Ok(v) => {
                    let snapshot = serde_json::from_value::<wire::Applied>(v.clone())
                        .ok()
                        .and_then(|a| a.snapshot)
                        .or_else(|| serde_json::from_value::<Snapshot>(v).ok());
                    if let Some(s) = snapshot {
                        accept(cache, s);
                    }
                }
                Err(f) => messages.push((format!("{}: {}", running.name, f.message()), f.class() == Class::Defect)),
            }
        }
        running.inflight = still;
        if running.busy.is_some_and(|(id, _)| !running.inflight.iter().any(|(_, p)| p.id == id)) {
            running.busy = None;
        }
        if !running.inflight.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(30));
        }
    }
    if let Some(field) = field {
        app.addins.field = field;
    }
    for (text, error) in messages {
        app.set_status(text, error);
    }
}

/// The add-in panel window and the Add-ins page.
pub(crate) fn show(app: &mut SolveApp, ctx: &egui::Context) {
    if !app.addins.scanned {
        rescan(&mut app.addins);
    }
    tick(app, ctx);
    show_panel(app, ctx);
    show_manage(app, ctx);
}

fn show_panel(app: &mut SolveApp, ctx: &egui::Context) {
    let Some(id) = app.addins.window.clone() else { return };
    let Some(running) = app.addins.running.get(&id) else { return };
    let title = running.name.clone();
    let stopped = running.stopped.clone();
    let module_ids: Vec<String> = running.modules.iter().map(|(d, _)| d.id.clone()).collect();
    let busy = running.busy;
    let pid = app.addins.running.get_mut(&id).and_then(|r| r.sup.current().map(|p| p.id()));
    let mut visible = true;
    let mut restart = false;
    let mut stop = false;
    let legend = app.addins.field.as_ref().map(|f| (format!("{} on {}", f.title, f.body), f.unit.clone(), f.low, f.high));
    let mut presentation = std::mem::take(&mut app.addins.presentation);
    let sink = app.ui_runtime.post();
    let mut presented: Vec<Arc<Described>> = Vec::new();
    egui::Window::new(format!("{title}  (add-in)"))
        .id(egui::Id::unique(("craft-addin-window", &id)))
        .open(&mut visible)
        .default_width(320.0)
        .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-24.0, 120.0))
        .resizable(true)
        .show(ctx, |ui| {
            match (&stopped, pid) {
                (Some(reason), _) => {
                    ui.colored_label(ui.visuals().warn_fg_color, reason);
                    restart = ui.button("Restart add-in").clicked();
                }
                (None, Some(pid)) => {
                    ui.horizontal(|ui| {
                        ui.weak(format!("Running as process {pid}"));
                        if busy.is_some_and(|(_, since)| since.elapsed() > Duration::from_millis(400)) {
                            ctx.request_repaint_after(Duration::from_millis(100));
                            stop = ui.button("Stop").clicked();
                        }
                    });
                }
                (None, None) => {}
            }
            if let Some((title, unit, low, high)) = &legend {
                legend_bar(ui, title, unit, *low, *high);
            }
            ui.separator();
            egui::ScrollArea::vertical().auto_shrink([false, true]).max_height(ctx.content_rect().height() * 0.7).show(ui, |ui| {
                for module in &module_ids {
                    if let Some(described) = app.ui_runtime.placement(app, module, None) {
                        crate::ui_kit::present::present(ui, &described, &mut presentation, &sink);
                        presented.push(described);
                    }
                }
            });
        });
    app.addins.presentation = presentation;
    if !presented.is_empty() {
        let mut rt = std::mem::take(&mut app.ui_runtime);
        for described in &presented {
            let report = rt.dispatch_placement(app, described, &mut WindowHost);
            for intent in report.stale {
                log::warn!("Stale add-in intent for {}", intent.node);
            }
        }
        app.ui_runtime = rt;
    }
    if stop
        && let Some((request, _)) = busy
        && let Some(p) = app.addins.running.get_mut(&id).and_then(|r| r.sup.current())
    {
        p.conn.cancel(request);
    }
    if restart {
        app.addins.running.remove(&id);
        open(app, &id);
    } else if !visible {
        app.addins.window = None;
    }
}

fn show_manage(app: &mut SolveApp, ctx: &egui::Context) {
    if !app.addins.manage {
        return;
    }
    let mut visible = true;
    let mut action: Option<(&'static str, String)> = None;
    egui::Window::new("Add-ins").id(egui::Id::unique("craft-addins-page")).open(&mut visible).default_width(480.0).collapsible(false).show(
        ctx,
        |ui| {
            ui.label("Add-ins are separate Craft programs that show their tools inside SolidCraft.");
            ui.weak("To install one, copy or unzip its folder (the one holding addin.json) into:");
            for root in &app.addins.roots {
                ui.monospace(root.display().to_string());
            }
            if app.addins.roots.is_empty() {
                ui.weak("(no folder: set SOLIDCRAFT_ADDINS)");
            }
            ui.add_space(8.0);
            if app.addins.found.is_empty() {
                ui.label("No add-ins found.");
            }
            for d in &app.addins.found {
                ui.separator();
                let name = name_of(d);
                let version = d.manifest.as_ref().map(|m| m.version.clone()).unwrap_or_default();
                ui.horizontal(|ui| {
                    ui.strong(&name);
                    ui.weak(&version);
                });
                match (&d.status, id_of(d)) {
                    (Status::Available(_), Some(id)) => {
                        let running = app.addins.running.get(id).is_some_and(|r| r.stopped.is_none());
                        ui.horizontal(|ui| {
                            ui.label(if running { "Installed, running" } else { "Installed" });
                            if ui.button("Open").clicked() {
                                action = Some(("open", id.to_owned()));
                            }
                            if running && ui.button("Stop").clicked() {
                                action = Some(("stop", id.to_owned()));
                            }
                        });
                        if let Some(r) = app.addins.running.get(id)
                            && !r.commands.is_empty()
                        {
                            let names: Vec<_> = r.commands.iter().map(|c| format!("{id}.{}", c.name)).collect();
                            ui.weak(format!("Commands: {}", names.join(", ")));
                        }
                    }
                    (Status::Blocked(f), _) => {
                        let text = match f.class() {
                            Class::Block => f.message().to_owned(),
                            _ => format!("Cannot be used: {}", f.message()),
                        };
                        ui.colored_label(ui.visuals().warn_fg_color, text);
                    }
                    (Status::Available(_), None) => {}
                }
            }
            ui.separator();
            if ui.button("Look again").clicked() {
                action = Some(("rescan", String::new()));
            }
        },
    );
    match action {
        Some(("open", id)) => open(app, &id),
        Some(("stop", id)) => {
            if let Some(mut r) = app.addins.running.remove(&id) {
                r.sup.stop(Duration::from_secs(2));
            }
            if app.addins.window.as_deref() == Some(id.as_str()) {
                app.addins.window = None;
            }
        }
        Some(("rescan", _)) => rescan(&mut app.addins),
        _ => {}
    }
    if !visible {
        app.addins.manage = false;
    }
}

/// The colour ramp of an add-in result, low to high, as the viewport draws it (the
/// curvature colours' ramp: flat's colour at `low`, tight's at `high`).
fn legend_bar(ui: &mut egui::Ui, title: &str, unit: &str, low: f64, high: f64) {
    let ramp = solidcraft_theme::Tokens::get().analysis.curvature;
    let col = |c: [f32; 3]| egui::Color32::from_rgb((c[0] * 255.0) as u8, (c[1] * 255.0) as u8, (c[2] * 255.0) as u8);
    ui.add_space(4.0);
    ui.strong(title);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width().min(260.0), 12.0), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let steps = 32;
    for i in 0..steps {
        let t = i as f32 / (steps - 1) as f32;
        let (a, b, u) = if t < 0.5 { (ramp[0], ramp[1], t * 2.0) } else { (ramp[1], ramp[2], t * 2.0 - 1.0) };
        let c = [a[0] + (b[0] - a[0]) * u, a[1] + (b[1] - a[1]) * u, a[2] + (b[2] - a[2]) * u];
        let x0 = rect.left() + rect.width() * i as f32 / steps as f32;
        let x1 = rect.left() + rect.width() * (i + 1) as f32 / steps as f32;
        painter.rect_filled(egui::Rect::from_x_y_ranges(x0..=x1, rect.y_range()), 0.0, col(c));
    }
    ui.horizontal(|ui| {
        ui.weak(format!("{} {unit}", short(low)));
        ui.add_space((rect.width() - 120.0).max(8.0));
        ui.weak(format!("{} {unit}", short(high)));
    });
}

fn short(v: f64) -> String {
    match v.abs() {
        a if a == 0.0 => "0".into(),
        a if a >= 1000.0 => format!("{v:.0}"),
        a if a >= 10.0 => format!("{v:.1}"),
        a if a >= 0.1 => format!("{v:.2}"),
        _ => format!("{v:.3e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_addin::node;

    /// The SDK's builders and this host's ui-intent must agree on every wire kind.
    #[test]
    fn sdk_trees_are_valid_ui_intent_nodes() {
        let m = "echo.panel";
        let tree = node::section(
            m,
            Some("Echo"),
            vec![
                node::heading("echo.panel/h", "Title"),
                node::body("echo.panel/b", "Text"),
                node::readout("echo.panel/r", "Peak", "213 MPa"),
                node::separator("echo.panel/s"),
                node::action("echo.panel/a", "Run", "echo.run", None),
                node::action("echo.panel/d", "Stop", "echo.stop", Some("Nothing is running.")),
                node::text_field("echo.panel/t", "Name", "x", 1),
                node::number_field("echo.panel/n", "Force", 10.0, Some("N"), Some(0.0), None, 1),
                node::choice("echo.panel/c", "Material", &[("steel", "Steel"), ("al", "Aluminium")], "steel", 1),
                node::notice("echo.panel/w", "warning", "Coarse mesh"),
                node::progress("echo.panel/p", "Solving", Some(0.5)),
            ],
        );
        wire::check_tree(m, &tree).unwrap();
        let node: Node = serde_json::from_value(tree).unwrap();
        if let Err(errors) = crate::ui_intent::validate(&node) {
            panic!("{errors:?}");
        }
    }

    #[test]
    fn a_set_shows_before_the_addin_answers() {
        let tree = node::section("echo.panel", None, vec![node::text_field("echo.panel/t", "Text", "", 1)]);
        let mut root: Node = serde_json::from_value(tree).unwrap();
        let id = NodeId::new("echo.panel/t").unwrap();
        assert!(set_value(&mut root, &id, &ValueData::Text("hi".into())));
        let NodeKind::Group { children, .. } = &root.kind else { panic!() };
        assert!(matches!(&children[0].kind, NodeKind::Value(v) if v.value == ValueData::Text("hi".into())));
        assert!(!set_value(&mut root, &NodeId::new("echo.panel/none").unwrap(), &ValueData::Bool(true)));
    }

    #[test]
    fn snapshots_out_of_order_or_outside_the_profile_are_not_shown() {
        let cache = Arc::new(Mutex::new(Cache::default()));
        let snap = |seq, root: Value| Snapshot { module: "echo.panel".into(), instance: 1, seq, root };
        accept(&cache, snap(5, node::body("echo.panel", "new")));
        accept(&cache, snap(3, node::body("echo.panel", "old")));
        let text = |c: &Cache| serde_json::to_value(c.root.as_ref().unwrap()).unwrap()["kind"]["text"]["text"]["user"].clone();
        assert_eq!(text(&cache.lock().unwrap()), json!("new"));
        accept(&cache, snap(6, json!({"id": "echo.panel", "kind": {"canvas": {}}})));
        let c = cache.lock().unwrap();
        assert!(c.root.is_none());
        assert!(c.problem.as_deref().unwrap().contains("canvas"));
    }
}
