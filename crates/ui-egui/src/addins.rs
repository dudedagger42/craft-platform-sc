//! Craft add-ins (private trial spike, feature `addins`).
//!
//! An add-in is a separate program in a folder with an `addin.json`, found under
//! `SOLIDCRAFT_ADDINS` (a path list) or `<exe dir>/addins`. Each one is a full workspace in the
//! workspace menu beside Design, Drawing and Render ([`workspace`]): its ribbon and docked panels
//! are drawn at once from the manifest, while the program starts in the background; commands
//! enable when it is ready. Its panels are ui-intent modules whose trees the program sends, drawn
//! by the kit's generic presenter in the panel runtime's docks ([`bridge`]). Leaving the
//! workspace keeps the program idle for a while (Preferences › Add-ins), then stops it; a running
//! command keeps it alive, with a line at the bottom of the window.

pub(crate) mod bridge;
pub(crate) mod overlay;
pub(crate) mod settings;
pub(crate) mod sweep;
pub(crate) mod workspace;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use craft_addin_host::craft_channel::commands::{self, CommandSpec};
use craft_addin_host::craft_channel::design::{self, FacePick};
use craft_addin_host::craft_channel::frame::Limits;
use craft_addin_host::craft_channel::goals as goals_wire;
use craft_addin_host::craft_channel::message::core::{self, CapabilityVersion, Product};
use craft_addin_host::craft_channel::message::{Class, Failure};
use craft_addin_host::craft_channel::Remedy;
use craft_addin_host::craft_channel::overlay as overlay_wire;
use craft_addin_host::craft_channel::ui::{self as wire, ModuleDecl, Snapshot};
use craft_addin_host::craft_channel::workspace::{self as ws_wire, Workspace};
use craft_addin_host::{
    AddinProcess, Discovered, Health, HostInfo, Incoming, LaunchSpec, Pending, PinStore, Status, Supervisor, TrustPolicy, Watchdog, discover,
};
use serde_json::{Value, json};

use crate::SolveApp;
use crate::ui_intent::{
    Act, ActKind, Dimensions, Effect, Frame, Host, HostCaps, InputSource, InstanceEpoch, Intent, IntentSink, Module, ModuleId, Node, NodeId,
    NodeKind, Outcome, PointerPrecision, Role, Screen, Text, TextEntry, TextRole, ValueData,
};
use settings::{Policy, Settings};

const START_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Default)]
pub(crate) struct State {
    scanned: bool,
    roots: Vec<PathBuf>,
    found: Vec<Discovered>,
    settings: Settings,
    settings_path: Option<PathBuf>,
    /// What the host installed and trusts, by add-in id (`addin-pins.json` beside the settings).
    pins: Arc<Mutex<PinStore>>,
    running: BTreeMap<String, Running>,
    starting: BTreeMap<String, Starting>,
    pub(crate) active: Option<workspace::Active>,
    base_layout: Option<solidcraft_engine::panels::Layout>,
    /// The layout to go back to when leaving could not switch at once (a tool was finishing).
    restore: Option<(String, solidcraft_engine::panels::WorkspaceId)>,
    pub(crate) bridge: bridge::Bridge,
    field: Option<Field>,
    generation: u64,
    /// The overlay sets every add-in has shown (drawn only while its workspace is open), and the
    /// counter that tells the scene they changed.
    overlays: Vec<overlay::Overlay>,
    overlay_counter: u64,
    /// The goals run of each add-in (the table stays after it ends, until the next run), and the
    /// counter that names runs.
    pub(crate) sweeps: BTreeMap<String, sweep::Sweep>,
    goal_runs: u32,
    timing: Option<Timing>,
    /// Woken from the channel threads when an add-in sends something.
    ctx: Option<egui::Context>,
    timings: Vec<String>,
    confirm_uninstall: Option<String>,
    page_note: Option<String>,
    /// The Add-ins page's search box.
    query: String,
    /// Each add-in's own icon (`icon` in its manifest), by id: decoded when the folders are
    /// scanned, uploaded on the next frame.
    logos: BTreeMap<String, Logo>,
}

/// An add-in's icon: the picture read from its folder, and its texture once uploaded.
struct Logo {
    image: Option<egui::ColorImage>,
    texture: Option<egui::TextureHandle>,
}

/// The side an add-in icon is scaled to: sharp in the workspace menu's tile and on the
/// workspace button at 2x.
const LOGO_SIDE: u32 = 128;

/// The add-in's icon file as an image `LOGO_SIDE` square, or why not.
fn read_logo(path: &std::path::Path) -> Result<egui::ColorImage, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let mut decoder = image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(2048);
    limits.max_image_height = Some(2048);
    limits.max_alloc = Some(64 << 20);
    decoder.limits(limits);
    let picture = decoder.decode().map_err(|e| e.to_string())?;
    if picture.width() < 32 || picture.width() != picture.height() {
        return Err(format!("{} x {}: not a square of at least 32 px", picture.width(), picture.height()));
    }
    let rgba = picture.resize_exact(LOGO_SIDE, LOGO_SIDE, image::imageops::FilterType::Lanczos3).to_rgba8();
    Ok(egui::ColorImage::from_rgba_unmultiplied([LOGO_SIDE as usize; 2], rgba.as_raw()))
}

fn read_logos(found: &[Discovered]) -> BTreeMap<String, Logo> {
    let mut logos = BTreeMap::new();
    for d in found {
        let (Some(id), Some(path)) = (id_of(d), d.icon()) else { continue };
        match read_logo(&path) {
            Ok(image) => {
                logos.insert(id.to_owned(), Logo { image: Some(image), texture: None });
            }
            Err(e) => log::warn!("add-in {id}: icon {}: {e}", path.display()),
        }
    }
    logos
}

/// The add-in's own icon once uploaded; hosts draw the generic plug until then.
pub(crate) fn logo(app: &SolveApp, id: &str) -> Option<egui::TextureId> {
    app.addins.logos.get(id).and_then(|l| l.texture.as_ref()).map(egui::TextureHandle::id)
}

/// The picture an add-in is shown with: its own icon, else the generic plug.
pub(crate) fn icon_of(app: &SolveApp, id: &str) -> crate::ui_kit::ItemIcon {
    logo(app, id).map_or_else(|| crate::plugin_images::GENERIC.into(), crate::ui_kit::ItemIcon::texture)
}

fn upload_logos(app: &mut SolveApp, ctx: &egui::Context) {
    for (id, logo) in &mut app.addins.logos {
        if let Some(image) = logo.image.take() {
            logo.texture = Some(ctx.load_texture(format!("addin-icon-{id}"), image, egui::TextureOptions::LINEAR));
        }
    }
}

/// How long opening a workspace took, for the trial's report and the Add-ins page.
struct Timing {
    addin: String,
    cold: bool,
    chosen: Instant,
    ribbon: Option<Instant>,
    drawn: Option<Instant>,
    ready: Option<Instant>,
    first_command: Option<Instant>,
    logged: u8,
}

impl Timing {
    fn new(addin: &str, cold: bool, chosen: Instant) -> Self {
        Self { addin: addin.to_owned(), cold, chosen, ribbon: None, drawn: None, ready: None, first_command: None, logged: 0 }
    }
    fn ms(&self, at: Option<Instant>) -> String {
        at.map_or_else(|| "-".into(), |t| format!("{} ms", t.saturating_duration_since(self.chosen).as_millis()))
    }
    fn line(&self) -> String {
        tr!(
            "addins.timing",
            addin = &self.addin,
            kind = if self.cold { tr!("addins.cold") } else { tr!("addins.warm") },
            ribbon = &self.ms(self.ribbon),
            panels = &self.ms(self.drawn),
            ready = &self.ms(self.ready),
            command = &self.ms(self.first_command)
        )
    }
}

/// An add-in's result coloured on a body: one value per position of the mesh it was sent.
struct Field {
    addin: String,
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
    selection: Option<(Vec<FacePick>, Vec<design::PointPick>)>,
    next_revision: u64,
}

enum Req {
    Describe(String),
    Intent(String),
    Command(String),
}

struct Running {
    sup: Supervisor,
    name: String,
    modules: Vec<(ModuleDecl, Arc<Mutex<Cache>>)>,
    commands: Vec<CommandSpec>,
    workspaces: Vec<Workspace>,
    inflight: Vec<(Req, Pending)>,
    seq: u64,
    stopped: Option<String>,
    /// The watchdog says the add-in does not answer: offer Wait (nothing) or Restart.
    unresponsive: Option<String>,
    sent: Sent,
    progress: Option<String>,
    /// Requests of a goals run in flight, by id.
    goal_pending: BTreeMap<u64, Pending>,
    /// The parameter list last sent as `goals.parameters`, and the history depth it was read at.
    params_sent: Option<Vec<goals_wire::Parameter>>,
    params_mark: Option<(usize, usize)>,
    /// When the user left its workspace; `None` while it is open.
    left_at: Option<Instant>,
}

impl Running {
    fn command_running(&self) -> Option<(u64, &str)> {
        self.inflight.iter().find_map(|(r, p)| match r {
            Req::Command(title) => Some((p.id, title.as_str())),
            _ => None,
        })
    }
}

struct Started {
    process: AddinProcess,
    modules: Vec<ModuleDecl>,
    commands: Vec<CommandSpec>,
    workspaces: Vec<Workspace>,
}

struct Starting {
    spec: LaunchSpec,
    name: String,
    rx: Receiver<Result<Started, Failure>>,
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
        let text = cache.and_then(|c| c.problem.clone()).unwrap_or_else(|| tr!("addins.loading").to_owned());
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

/// Intents from the docked add-in panels are dispatched here, outside the desktop module frame.
struct DockHost;

impl Host for DockHost {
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

/// The launch check of this host: pins are the installer's record, the Developer add-ins switch
/// lets an unpinned, unsigned add-in run and pins it on first use.
fn trust_of(state: &State) -> TrustPolicy {
    let mut trust = TrustPolicy::enforcing(state.pins.clone(), state.roots.first().cloned());
    trust.developer_addins = state.settings.developer_addins;
    trust
}

/// Developer add-ins are pinned by what their folder holds at first use; after a rebuild the pin
/// no longer matches, so this drops it and the next launch pins the new build.
fn forget_pin(app: &mut SolveApp, id: &str) {
    if let Ok(mut pins) = app.addins.pins.lock() {
        pins.remove(id);
        if let Some(path) = pins_path(app.addins.settings_path.as_deref())
            && let Err(e) = pins.save(&path)
        {
            log::warn!("add-ins: pins not saved to {}: {e}", path.display());
        }
    }
}

/// Where add-ins may write: `add-ins-data` beside the settings; the host makes one folder per add-in.
fn data_dir_of(state: &State) -> Option<PathBuf> {
    state.settings_path.as_deref().and_then(Path::parent).map(|d| d.join("addins-data"))
}

fn pins_path(settings: Option<&Path>) -> Option<PathBuf> {
    settings.and_then(Path::parent).map(|d| d.join("addin-pins.json"))
}

fn host_info(trust: TrustPolicy, data_dir: Option<PathBuf>) -> HostInfo {
    let offer = |name: &str, major, minor| CapabilityVersion { name: name.into(), major, minor };
    HostInfo {
        product: Product { id: "solidcraft".into(), name: "SolidCraft".into(), version: env!("CARGO_PKG_VERSION").into() },
        platform: HostInfo::platform_here(),
        offers: vec![
            offer(core::NAME, core::MAJOR, core::MINOR),
            offer(wire::NAME, wire::MAJOR, wire::MINOR),
            offer(commands::NAME, commands::MAJOR, commands::MINOR),
            offer(design::DESIGN, design::MAJOR, design::MINOR),
            offer(design::VALUES, design::MAJOR, design::VALUES_MINOR),
            offer(overlay_wire::OVERLAY, overlay_wire::MAJOR, overlay_wire::MINOR),
            offer(goals_wire::GOALS, goals_wire::MAJOR, goals_wire::MINOR),
            offer(ws_wire::NAME, ws_wire::MAJOR, ws_wire::MINOR),
        ],
        limits: Limits::default(),
        watchdog: Watchdog::default(),
        trust,
        data_dir,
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
    state.found = discover(&state.roots, &HostInfo::platform_here(), &host_info(TrustPolicy::off(), None).offers);
    state.logos = read_logos(&state.found);
    if !state.scanned {
        state.settings_path = settings::path(&state.roots);
        state.settings = settings::load(state.settings_path.as_deref());
        state.pins = Arc::new(Mutex::new(pins_path(state.settings_path.as_deref()).and_then(|p| PinStore::load(&p).ok()).unwrap_or_default()));
    }
    state.scanned = true;
}

/// The first scan, then the add-ins that start with SolidCraft.
fn ensure_scanned(app: &mut SolveApp) {
    if app.addins.scanned {
        return;
    }
    rescan(&mut app.addins);
    let at_startup: Vec<String> = installed(app)
        .iter()
        .filter_map(|d| id_of(d))
        .filter(|id| app.addins.settings.of(id).policy == Policy::AtStartup)
        .map(str::to_owned)
        .collect();
    for id in at_startup {
        launch(app, &id);
    }
}

fn name_of(d: &Discovered) -> String {
    d.manifest.as_ref().map_or_else(|| d.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), |m| m.name.clone())
}

fn id_of(d: &Discovered) -> Option<&str> {
    d.manifest.as_ref().map(|m| m.id.as_str())
}

/// One folder per add-in: the version the user updated to, else the first found. Folders whose
/// manifest cannot be read are listed too, so the user sees why.
fn installed(app: &SolveApp) -> Vec<&Discovered> {
    let mut out: Vec<&Discovered> = Vec::new();
    for d in &app.addins.found {
        let Some(id) = id_of(d) else {
            out.push(d);
            continue;
        };
        let pinned = app.addins.settings.of(id).folder;
        if let Some(i) = out.iter().position(|o| id_of(o) == Some(id)) {
            if pinned.as_ref() == Some(&d.dir) {
                out[i] = d;
            }
        } else {
            out.push(d);
        }
    }
    out
}

fn usable(app: &SolveApp, id: &str) -> bool {
    app.addins.settings.of(id).enabled && installed(app).iter().any(|d| id_of(d) == Some(id) && matches!(d.status, Status::Available(_)))
}

fn ready(app: &SolveApp, id: &str) -> bool {
    app.addins.running.get(id).is_some_and(|r| r.stopped.is_none())
}

/// The add-ins' workspaces for the workspace menu, then "Add more...". Only add-ins that can open
/// are listed (FieldCraft first); one that is blocked or has no workspace shows its reason on
/// Preferences > Add-ins only. Every row is a large row like Design's, Drawing's and Render's: the
/// add-in's icon on a tile, its name, a line saying what it is and its ribbon tabs, so all rows
/// are one height.
pub(crate) fn switcher_items(app: &SolveApp) -> Vec<crate::ui_kit::Item> {
    let mut items = Vec::new();
    let mut found = installed(app);
    found.sort_by_key(|d| id_of(d) != Some("fieldcraft"));
    for d in found {
        let Some(id) = id_of(d) else { continue };
        let per = app.addins.settings.of(id);
        if !per.enabled || !per.in_dropdown || !matches!(d.status, Status::Available(_)) {
            continue;
        }
        let declared = workspace::declaration(app, id, None);
        if declared.is_none() {
            continue;
        }
        let name = declared.as_ref().map_or_else(|| name_of(d), |w| w.name.clone());
        let ws = declared.as_ref().map(|w| w.id.clone()).unwrap_or_default();
        let mut item = crate::context_menu::act("ui.addins.open", &name, "").with(json!({ "addin": id, "workspace": ws }));
        item.icon = icon_of(app, id);
        let current = app.addins.active.as_ref().is_some_and(|a| a.addin == id);
        if current {
            item = item.key("current");
        }
        let about = d.manifest.as_ref().map(|m| first_sentence(&m.description)).filter(|s| !s.is_empty());
        let first = about.unwrap_or_else(|| tr!("addins.menu_about", name = &name));
        let tabs = declared.as_ref().map(|w| w.ribbon.iter().map(|t| t.name.as_str()).collect::<Vec<_>>().join(" · ")).filter(|t| !t.is_empty());
        let version = d.manifest.as_ref().map(|m| tr!("addins.menu_version", version = &m.version)).unwrap_or_default();
        item.aliases.push(format!("workspace:menu:addin:{id}"));
        items.push(item.detail(crate::ui_kit::ItemDetail {
            lines: vec![first, tabs.unwrap_or(version)],
            badge: current.then(|| tr!("ui.workspace_current").to_string()),
            ramp: None,
        }));
    }
    if app.addins.settings.show_add_more {
        let mut more = crate::context_menu::act("ui.addins.manage", tr!("addins.add_more"), "plus");
        more.aliases.push("workspace:menu:add_more".into());
        items.push(more.detail(crate::ui_kit::ItemDetail {
            lines: vec![tr!("addins.add_more_about").to_owned(), tr!("addins.add_more_where").to_owned()],
            badge: None,
            ramp: None,
        }));
    }
    items
}

/// A manifest description's first sentence, for a one-line menu row.
fn first_sentence(text: &str) -> String {
    let text = text.trim();
    text.find(". ").map_or(text, |end| &text[..=end]).trim_end_matches('.').to_owned()
}

pub(crate) fn run(app: &mut SolveApp, action: &str, params: &Value) {
    match action {
        "ui.addins.manage" => {
            rescan(&mut app.addins);
            crate::prefs::open_at(app, crate::prefs::PAGE_ADDINS);
        }
        "ui.addins.open" => {
            let addin = params.get("addin").and_then(Value::as_str).unwrap_or_default().to_owned();
            let ws = params.get("workspace").and_then(Value::as_str).unwrap_or_default().to_owned();
            if let Err(e) = crate::workspace::enter(app, &workspace::host_id(&addin, &ws)) {
                app.set_status(e, true);
            }
        }
        _ => {}
    }
}

/// Starts the add-in's program on a background thread; [`poll_starting`] takes it over.
fn launch(app: &mut SolveApp, id: &str) {
    if app.addins.starting.contains_key(id) || app.addins.running.get(id).is_some_and(|r| r.stopped.is_none()) || !usable(app, id) {
        return;
    }
    let Some(d) = installed(app).into_iter().find(|d| id_of(d) == Some(id)) else { return };
    let Status::Available(spec) = &d.status else { return };
    let (spec, name) = (spec.clone(), name_of(d));
    let (tx, rx) = mpsc::channel();
    let thread_spec = spec.clone();
    let wake = app.addins.ctx.clone();
    let info = host_info(trust_of(&app.addins), data_dir_of(&app.addins));
    let started = std::thread::Builder::new().name(format!("craft-addin-start-{id}")).spawn(move || {
        let _ = tx.send(start_process(&thread_spec, &info, wake.clone()));
        if let Some(ctx) = wake {
            ctx.request_repaint();
        }
    });
    match started {
        Ok(_) => {
            app.addins.starting.insert(id.to_owned(), Starting { spec, name, rx });
        }
        Err(e) => app.set_status(tr!("addins.could_not_start", name = &name, error = &e.to_string()), true),
    }
}

/// Starts the program and reads its declarations. Every message it sends later wakes the window.
fn start_process(spec: &LaunchSpec, info: &HostInfo, wake: Option<egui::Context>) -> Result<Started, Failure> {
    let process = AddinProcess::launch(spec, info, START_TIMEOUT)?;
    if let Some(ctx) = wake {
        process.conn.set_waker(Arc::new(move || ctx.request_repaint()));
    }
    let modules: wire::Modules = serde_json::from_value(process.call(wire::MODULES, &json!({}), START_TIMEOUT)?)
        .map_err(|e| core::Code::Protocol.failure("The add-in's module list is malformed.").with_detail(e.to_string()))?;
    let commands = process
        .call(commands::LIST, &json!({}), START_TIMEOUT)
        .ok()
        .and_then(|v| serde_json::from_value::<commands::List>(v).ok())
        .map(|l| l.commands)
        .unwrap_or_default();
    let workspaces = if process.negotiated.minor(ws_wire::NAME, ws_wire::MAJOR).is_some() {
        process
            .call(ws_wire::LIST, &json!({}), START_TIMEOUT)
            .ok()
            .and_then(|v| serde_json::from_value::<ws_wire::Workspaces>(v).ok())
            .map(|l| l.workspaces)
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    Ok(Started { process, modules: modules.modules, commands, workspaces })
}

fn poll_starting(app: &mut SolveApp) {
    let ids: Vec<String> = app.addins.starting.keys().cloned().collect();
    for id in ids {
        let result = match app.addins.starting.get(&id).map(|s| s.rx.try_recv()) {
            Some(Ok(r)) => r,
            Some(Err(TryRecvError::Empty)) | None => continue,
            Some(Err(TryRecvError::Disconnected)) => Err(core::Code::Internal.failure("The add-in's start thread ended.")),
        };
        let Some(starting) = app.addins.starting.remove(&id) else { continue };
        match result {
            Ok(started) => adopt(app, &id, starting, started),
            Err(f) => {
                // A developer add-in that changed since it was allowed: offer to trust this build.
                let changed = matches!(&f, Failure::Block { remedy: Some(Remedy::TrustBuild), .. }) && app.addins.settings.developer_addins;
                let text = tr!("addins.could_not_start", name = &starting.name, error = f.message());
                set_notes(app, &id, Some(text.clone()), !changed);
                set_trust_offer(app, &id, changed);
                app.set_status(text, f.class() == Class::Defect);
            }
        }
    }
}

fn set_trust_offer(app: &SolveApp, id: &str, offer: bool) {
    let Some(active) = app.addins.active.as_ref().filter(|a| a.addin == id) else { return };
    if let Ok(mut b) = app.addins.bridge.0.try_borrow_mut() {
        for p in &active.decl.panels {
            b.views.entry(p.module.clone()).or_default().trust = offer;
        }
    }
}

/// "Trust this build": the user allows the developer add-in as it is now. Only with the switch
/// on, and only on this click; the pin is saved and the add-in started.
fn trust_this_build(app: &mut SolveApp, id: &str) {
    let Some(d) = installed(app).into_iter().find(|d| id_of(d) == Some(id)) else { return };
    let Status::Available(spec) = &d.status else { return };
    let Some(ts) = spec.trust.clone() else { return };
    let exe = spec.executable.clone();
    let policy = trust_of(&app.addins);
    match craft_addin_host::trust::trust_build(&policy, &ts, &exe) {
        Ok(_) => {
            if let Ok(pins) = app.addins.pins.lock()
                && let Some(path) = pins_path(app.addins.settings_path.as_deref())
                && let Err(e) = pins.save(&path)
            {
                log::warn!("add-ins: pins not saved to {}: {e}", path.display());
            }
            set_trust_offer(app, id, false);
            launch(app, id);
        }
        Err(f) => {
            app.set_status(f.message().to_owned(), false);
            set_notes(app, id, Some(f.message().to_owned()), true);
        }
    }
}

fn set_notes(app: &SolveApp, id: &str, note: Option<String>, restart: bool) {
    let Some(active) = app.addins.active.as_ref().filter(|a| a.addin == id) else { return };
    if let Ok(mut b) = app.addins.bridge.0.try_borrow_mut() {
        for p in &active.decl.panels {
            let view = b.views.entry(p.module.clone()).or_default();
            view.note = note.clone();
            view.restart = restart;
        }
    }
}

fn adopt(app: &mut SolveApp, id: &str, starting: Starting, started: Started) {
    // A developer add-in is pinned on its first launch, so the next one is checked against it.
    if let Some(v) = started.process.verified.as_ref().filter(|v| v.first_use) {
        if let Ok(mut pins) = app.addins.pins.lock() {
            pins.set(id, v.pin.clone());
            if let Some(path) = pins_path(app.addins.settings_path.as_deref())
                && let Err(e) = pins.save(&path)
            {
                log::warn!("add-ins: pins not saved to {}: {e}", path.display());
            }
        }
    }
    let mut sup = Supervisor::new(starting.spec, host_info(trust_of(&app.addins), data_dir_of(&app.addins)));
    sup.timeout = START_TIMEOUT;
    sup.adopt(started.process);
    let epoch = sup.generation;
    let mut placed = Vec::new();
    for decl in started.modules {
        // Module ids are namespaced by add-in so one cannot take another's (or the host's) id.
        let owned = decl.id.strip_prefix(id).is_some_and(|rest| rest.starts_with('.'));
        let Ok(module_id) = ModuleId::new(decl.id.clone()) else { continue };
        if !owned {
            log::warn!("Add-in {id}: module {} is outside its namespace", decl.id);
            if let Ok(mut b) = app.addins.bridge.0.try_borrow_mut() {
                b.views.entry(decl.id.clone()).or_default().note =
                    Some(tr!("addins.outside_namespace", name = &starting.name, module = &decl.id, addin = id));
            }
            continue;
        }
        let cache = Arc::new(Mutex::new(Cache { epoch, ..Cache::default() }));
        app.ui_runtime.register(Box::new(RemoteModule { id: module_id, cache: cache.clone() }));
        if let Ok(mut b) = app.addins.bridge.0.try_borrow_mut() {
            b.views.entry(decl.id.clone()).or_default().title = tr!("addins.panel_title", name = &starting.name, panel = &decl.title);
        }
        placed.push((decl, cache));
    }
    let open = app.addins.active.as_ref().filter(|a| a.addin == id).map(|a| a.decl.id.clone());
    let mut running = Running {
        sup,
        name: starting.name,
        modules: placed,
        commands: started.commands,
        workspaces: started.workspaces,
        inflight: Vec::new(),
        seq: 0,
        stopped: None,
        unresponsive: None,
        sent: Sent::default(),
        progress: None,
        goal_pending: BTreeMap::new(),
        params_sent: None,
        params_mark: None,
        left_at: if open.is_some() { None } else { Some(Instant::now()) },
    };
    if let Some(p) = running.sup.current() {
        for (decl, _) in &running.modules {
            running.inflight.push((Req::Describe(decl.id.clone()), p.request(wire::DESCRIBE, &wire::Describe { module: decl.id.clone() })));
        }
        if let Some(ws) = &open {
            let _ = p.conn.notify(ws_wire::ENTER, &workspace::switch_note(ws));
        }
    }
    let placed: Vec<String> = running.modules.iter().map(|(d, _)| d.id.clone()).collect();
    app.addins.running.insert(id.to_owned(), running);
    if let Ok(mut b) = app.addins.bridge.0.try_borrow_mut() {
        for module in placed {
            let view = b.views.entry(module).or_default();
            view.note = None;
            view.restart = false;
        }
    }
    if let Some(t) = app.addins.timing.as_mut().filter(|t| t.addin == id && t.ready.is_none()) {
        t.ready = Some(Instant::now());
    }
}

/// The user opened one of the add-in's workspaces.
fn entered(app: &mut SolveApp, id: &str, ws: &str) {
    match app.addins.running.get_mut(id).filter(|r| r.stopped.is_none()) {
        Some(r) => {
            r.left_at = None;
            if let Some(p) = r.sup.current() {
                let _ = p.conn.notify(ws_wire::ENTER, &workspace::switch_note(ws));
            }
            if let Some(t) = app.addins.timing.as_mut().filter(|t| t.ready.is_none()) {
                t.ready = Some(Instant::now());
            }
        }
        None => launch(app, id),
    }
}

/// The user left it: the program idles until the grace period ends.
fn left(app: &mut SolveApp, id: &str, ws: &str) {
    if let Some(r) = app.addins.running.get_mut(id) {
        r.left_at = Some(Instant::now());
        if let Some(p) = r.sup.current() {
            let _ = p.conn.notify(ws_wire::LEAVE, &workspace::switch_note(ws));
        }
    }
    report_timing(app, true);
}

/// Stops the add-in's program off the UI thread. Its result leaves the view.
fn stop(app: &mut SolveApp, id: &str) {
    app.addins.starting.remove(id);
    if let Some(mut r) = app.addins.running.remove(id)
        && let Some(p) = r.sup.take()
    {
        let _ = std::thread::Builder::new().name("craft-addin-stop".into()).spawn(move || p.shutdown(Duration::from_secs(2)));
    }
    if app.addins.field.as_ref().is_some_and(|f| f.addin == id) {
        app.addins.field = None;
    }
    if let Some(sw) = app.addins.sweeps.get_mut(id) {
        sw.interrupted(&mut NoPort, "the add-in was stopped");
    }
    clear_overlays(&mut app.addins, id, None);
    let name = installed(app).into_iter().find(|d| id_of(d) == Some(id)).map(name_of).unwrap_or_default();
    set_notes(app, id, Some(tr!("addins.stopped", name = &name)), true);
}

fn settings_changed(app: &mut SolveApp) {
    settings::save(app.addins.settings_path.as_deref(), &app.addins.settings);
    let off: Vec<String> = app.addins.running.keys().filter(|id| !app.addins.settings.of(id).enabled).cloned().collect();
    for id in off {
        if workspace::active_addin(app) == Some(id.as_str())
            && let Some(reason) = workspace::leave_best_effort(app)
        {
            app.set_status(reason, true);
        }
        stop(app, &id);
    }
}

fn run_command(app: &mut SolveApp, id: &str, command: &str) {
    match command {
        "goals-run" => return start_sweep(app, id),
        "goals-apply" => return apply_best(app, id),
        _ => {}
    }
    let Some(r) = app.addins.running.get_mut(id) else { return };
    // The command acts on the selection the user sees now, which may be newer than the last
    // frame's sync.
    sync_design(&app.session, r);
    let title = r.commands.iter().find(|c| c.name == command).map_or_else(|| command.to_owned(), |c| c.title.clone());
    let Some(p) = r.sup.current() else { return };
    let pending = p.request(commands::RUN, &commands::Run { name: command.to_owned(), params: json!({}) });
    r.inflight.push((Req::Command(title), pending));
    if let Some(t) = app.addins.timing.as_mut().filter(|t| t.addin == id && t.first_command.is_none()) {
        t.first_command = Some(Instant::now());
    }
}

/// The add-in's process as the sweep driver's port.
struct ProcPort<'a> {
    process: &'a AddinProcess,
    pending: &'a mut BTreeMap<u64, Pending>,
}

impl sweep::Port for ProcPort<'_> {
    fn request(&mut self, method: &str, params: Value) -> u64 {
        let p = self.process.request(method, &params);
        let id = p.id;
        self.pending.insert(id, p);
        id
    }
    fn poll(&mut self, ticket: u64) -> Option<sweep::Answer> {
        let result = self.pending.get(&ticket)?.try_take()?;
        self.pending.remove(&ticket);
        Some(match result {
            Ok(v) => sweep::Answer::Ok(v),
            Err(f) if f.class() == Class::Stopped => sweep::Answer::Stopped,
            Err(f) => sweep::Answer::Refused(f.message().to_owned()),
        })
    }
    fn notify(&mut self, method: &str, params: Value) {
        let _ = self.process.conn.notify(method, &params);
    }
    fn cancel(&mut self, ticket: u64) {
        self.pending.remove(&ticket);
        self.process.conn.cancel(ticket);
    }
}

/// A port with nobody behind it (the add-in is gone): requests are never answered.
struct NoPort;

impl sweep::Port for NoPort {
    fn request(&mut self, _: &str, _: Value) -> u64 {
        0
    }
    fn poll(&mut self, _: u64) -> Option<sweep::Answer> {
        None
    }
    fn notify(&mut self, _: &str, _: Value) {}
    fn cancel(&mut self, _: u64) {}
}

/// The ribbon's Run goals: a run on a copy of the design as it is now.
fn start_sweep(app: &mut SolveApp, id: &str) {
    if app.addins.sweeps.get(id).is_some_and(|s| s.active()) {
        app.set_status("A goals run is already going: stop it first.", true);
        return;
    }
    let Some(r) = app.addins.running.get_mut(id) else { return };
    sync_design(&app.session, r);
    let Some(process) = r.sup.current() else { return };
    if process.negotiated.minor(goals_wire::GOALS, goals_wire::MAJOR).is_none() {
        app.set_status("This add-in does not offer goals.", true);
        return;
    }
    app.addins.goal_runs += 1;
    let run = format!("g-{:04}", app.addins.goal_runs);
    let mark = (app.session.undo.len(), app.session.redo.len());
    let mut port = ProcPort { process, pending: &mut r.goal_pending };
    let sw = sweep::Sweep::start(id, &run, app.session.scratch(), mark, &mut port);
    app.addins.sweeps.insert(id.to_owned(), sw);
}

/// The ribbon's Apply best: one parameter change on the design (one undo step); the design then
/// differs from what the add-in solved, which it notices through the new bodies.
fn apply_best(app: &mut SolveApp, id: &str) {
    let Some(sw) = app.addins.sweeps.get(id) else { return };
    match sw.apply_best() {
        Ok((name, expression)) => match app.run("parameters.change", json!({"name": name, "expression": expression})) {
            Ok(_) => {
                if let Some(sw) = app.addins.sweeps.get_mut(id) {
                    sw.applied = true;
                }
                app.set_status(format!("{name} set to {expression}"), false);
            }
            Err(e) => app.set_status(e, true),
        },
        Err(why) => app.set_status(why, true),
    }
}

/// Moves every sweep along: answers, finished rebuilds, the next point. A sweep whose add-in
/// exited is interrupted (its table stays).
fn pump_sweeps(app: &mut SolveApp) {
    let mark = (app.session.undo.len(), app.session.redo.len());
    for (id, sw) in app.addins.sweeps.iter_mut() {
        if !sw.active() {
            continue;
        }
        match app.addins.running.get_mut(id) {
            Some(r) if r.stopped.is_none() => {
                let Some(process) = r.sup.current() else { continue };
                let mut port = ProcPort { process, pending: &mut r.goal_pending };
                sw.pump(&mut port, mark);
            }
            Some(r) => {
                let reason = r.stopped.clone().unwrap_or_default();
                sw.interrupted(&mut NoPort, &reason);
            }
            None => sw.interrupted(&mut NoPort, "the add-in is not running"),
        }
    }
}

fn report_timing(app: &mut SolveApp, done: bool) {
    let Some(t) = app.addins.timing.as_mut() else { return };
    if t.drawn.is_none()
        && let Some(first) = app.addins.bridge.0.try_borrow().ok().and_then(|b| b.first_draw)
    {
        t.drawn = Some(first);
    }
    let stage = u8::from(t.drawn.is_some() && t.ready.is_some()) + u8::from(t.first_command.is_some());
    if stage > t.logged || (done && stage == 0) {
        t.logged = stage;
        let line = t.line();
        log::info!("craft add-in timing: {line}");
        if let Some(dir) = app.addins.settings_path.as_ref().and_then(|p| p.parent()) {
            use std::io::Write as _;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("addins-timings.log")) {
                let _ = writeln!(f, "{line}");
            }
        }
        if t.logged == 1 || app.addins.timings.is_empty() {
            app.addins.timings.push(line);
        } else if let Some(last) = app.addins.timings.last_mut() {
            *last = line;
        }
    }
    if done {
        app.addins.timing = None;
    }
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
            c.problem = Some(tr!("addins.panel_unshowable", error = &e));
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
    send_parameters(session, running);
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
        for (b, mesh) in shown.iter().zip(meshes.iter().cloned()) {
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
    let mut faces: Vec<FacePick> = Vec::new();
    let mut points: Vec<design::PointPick> = Vec::new();
    for s in &session.selection {
        if let solidcraft_engine::Sel::Face { body, index, point } = s {
            let Ok(face) = u32::try_from(*index) else { continue };
            faces.push(FacePick { body: body.clone(), face });
            // A picked face also gives the point it was picked at, with the surface's outward
            // normal there: where a streamline can start (design 0.2 `selection.points`).
            if let Some(mesh) = shown.iter().zip(&meshes).find(|(b, _)| b.name == *body).map(|(_, m)| m) {
                points.extend(pick_point(body, face, mesh, [point.x, point.y, point.z]).into_iter().take(points_left(&points)));
            }
        }
    }
    let now = (faces, points);
    if running.sent.selection.as_ref() != Some(&now) {
        let _ = process.conn.notify(design::SELECTION, &design::Selection { faces: now.0.clone(), points: now.1.clone() });
        running.sent.selection = Some(now);
    }
}

/// The design's parameters as `goals.parameters`, sent when the list changes (and read only when
/// the history depth did): user and feature and sketch ones, user ones first.
fn send_parameters(session: &solidcraft_engine::Session, running: &mut Running) {
    let Some(process) = running.sup.current() else { return };
    if process.negotiated.minor(goals_wire::GOALS, goals_wire::MAJOR).is_none() {
        return;
    }
    let mark = (session.undo.len(), session.redo.len());
    if running.params_mark == Some(mark) {
        return;
    }
    running.params_mark = Some(mark);
    let source = |s: &str| match s {
        "user" => Some(goals_wire::Source::User),
        "feature" => Some(goals_wire::Source::Feature),
        "sketch" => Some(goals_wire::Source::Sketch),
        _ => None,
    };
    let mut list: Vec<goals_wire::Parameter> = session
        .doc
        .param_rows()
        .into_iter()
        .filter(|r| r.error.is_none() && r.text.is_none())
        .filter_map(|r| {
            Some(goals_wire::Parameter { name: r.name, expression: r.expression, value: r.value?, unit: r.unit, source: source(r.source)? })
        })
        .take(goals_wire::MAX_PARAMETERS)
        .collect();
    list.sort_by_key(|p| match p.source {
        goals_wire::Source::User => 0,
        goals_wire::Source::Feature => 1,
        goals_wire::Source::Sketch => 2,
    });
    if running.params_sent.as_ref() != Some(&list) {
        let _ = process.conn.notify(goals_wire::PARAMETERS, &goals_wire::Parameters { parameters: list.clone() });
        running.params_sent = Some(list);
    }
}

/// Room left in `selection.points` (the channel caps it).
fn points_left(points: &[design::PointPick]) -> usize {
    design::MAX_POINTS.saturating_sub(points.len())
}

/// The point picked on `face` of a body, with the outward normal of the triangle of that face
/// nearest to it (its vertex normals averaged, else its winding).
fn pick_point(body: &str, face: u32, mesh: &solidcraft_engine::geom::Mesh, at: [f64; 3]) -> Option<design::PointPick> {
    let d2 = |p: [f64; 3]| (p[0] - at[0]).powi(2) + (p[1] - at[1]).powi(2) + (p[2] - at[2]).powi(2);
    let (t, _) = mesh
        .triangles
        .iter()
        .enumerate()
        .filter(|(t, _)| mesh.tri_face.get(*t) == Some(&face))
        .map(|(t, tri)| {
            let c = tri.map(|i| mesh.positions.get(i as usize).map_or([f64::NAN; 3], |p| [p.x, p.y, p.z]));
            (t, d2([(c[0][0] + c[1][0] + c[2][0]) / 3.0, (c[0][1] + c[1][1] + c[2][1]) / 3.0, (c[0][2] + c[1][2] + c[2][2]) / 3.0]))
        })
        .filter(|(_, d)| d.is_finite())
        .min_by(|a, b| a.1.total_cmp(&b.1))?;
    let tri = mesh.triangles.get(t)?;
    let vertex = |i: u32| mesh.positions.get(i as usize).map(|p| [p.x, p.y, p.z]);
    let [a, b, c] = [vertex(tri[0])?, vertex(tri[1])?, vertex(tri[2])?];
    let mut n = if mesh.normals.len() == mesh.positions.len() {
        let mut n = [0.0; 3];
        for i in tri {
            let v = mesh.normals.get(*i as usize)?;
            n = [n[0] + v.x, n[1] + v.y, n[2] + v.z];
        }
        n
    } else {
        let (u, v) = ([b[0] - a[0], b[1] - a[1], b[2] - a[2]], [c[0] - a[0], c[1] - a[1], c[2] - a[2]]);
        [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]]
    };
    let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    if !(len > 1e-12) {
        return None;
    }
    n = [n[0] / len, n[1] / len, n[2] / len];
    Some(design::PointPick { body: body.to_owned(), face: Some(face), position: at, normal: n })
}

/// The add-in's result shown on a body, only while its workspace is open.
fn shown_field(app: &SolveApp) -> Option<&Field> {
    app.addins.field.as_ref().filter(|f| workspace::active_addin(app) == Some(f.addin.as_str()))
}

/// What a body is coloured by, while an add-in's result for its current mesh is shown.
pub(crate) fn field_of(app: &SolveApp, b: &solidcraft_engine::doc::ModelBody) -> Option<(Arc<solidcraft_engine::geom::Mesh>, Arc<Vec<f32>>)> {
    let f = shown_field(app)?;
    (f.body == b.name && Arc::ptr_eq(&f.mesh, &b.mesh())).then(|| (f.mesh.clone(), f.values.clone()))
}

/// Changes whenever the shown result does; 0 while none is shown.
pub(crate) fn field_generation(app: &SolveApp) -> u64 {
    shown_field(app).map_or(0, |f| f.generation)
}

pub(crate) fn field_mode(app: &SolveApp) -> Option<solidcraft_viewport::AnalysisMode> {
    let f = shown_field(app)?;
    Some(solidcraft_viewport::AnalysisMode::Values { low: f.low, high: f.high })
}

/// Most overlay sets one add-in shows at a time.
const MAX_OVERLAY_SETS: usize = 16;

/// An `overlay.show` or `overlay.clear` from add-in `id`. `bodies` are the meshes it was sent (by
/// name and revision): a set computed for another revision shows nothing, nor does an invalid one.
fn apply_overlay(state: &mut State, id: &str, method: &str, params: Value, bodies: &[(String, u64, Arc<solidcraft_engine::geom::Mesh>)]) {
    if method == overlay_wire::CLEAR {
        let which = serde_json::from_value::<overlay_wire::Clear>(params).ok().and_then(|c| c.id);
        clear_overlays(state, id, which.as_deref());
        return;
    }
    let set = match serde_json::from_value::<overlay_wire::Set>(params) {
        Ok(set) => set,
        Err(e) => return log::warn!("Add-in {id}: overlay.show is not a set: {e}"),
    };
    if let Err(e) = set.check() {
        return log::warn!("Add-in {id}: overlay set refused: {e}");
    }
    let Some(mesh) = bodies.iter().find(|(n, r, _)| *n == set.body && *r == set.revision).map(|(_, _, m)| m.clone()) else {
        return log::info!("Add-in {id}: overlay `{}` is for a revision of {} that is not the current one", set.id, set.body);
    };
    let (mut lo, mut hi) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
    for p in &mesh.positions {
        for (k, c) in [p.x, p.y, p.z].into_iter().enumerate() {
            lo[k] = lo[k].min(c);
            hi[k] = hi[k].max(c);
        }
    }
    let diag = (0..3).map(|k| (hi[k] - lo[k]).powi(2)).sum::<f64>().sqrt();
    let diag = if diag.is_finite() && diag > 0.0 { diag } else { 100.0 };
    let (runs, decimated) = overlay::lines_of(&set, diag);
    state.overlays.retain(|o| !(o.addin == id && o.set.id == set.id));
    if state.overlays.iter().filter(|o| o.addin == id).count() >= MAX_OVERLAY_SETS {
        return log::warn!("Add-in {id}: more than {MAX_OVERLAY_SETS} overlay sets; `{}` is not shown", set.id);
    }
    if decimated {
        log::info!("Add-in {id}: overlay `{}` has more lines than one set draws; points were dropped", set.id);
    }
    state.overlay_counter += 1;
    state.overlays.push(overlay::Overlay { addin: id.to_owned(), set, mesh, runs, generation: state.overlay_counter });
}

/// Removes add-in `id`'s set `which`, or all of its sets.
fn clear_overlays(state: &mut State, id: &str, which: Option<&str>) {
    let before = state.overlays.len();
    state.overlays.retain(|o| !(o.addin == id && which.is_none_or(|w| o.set.id == w)));
    if state.overlays.len() != before {
        state.overlay_counter += 1;
    }
}

/// Drops the sets whose body is gone or has another mesh now (the design changed).
fn prune_overlays(app: &mut SolveApp) {
    if app.addins.overlays.is_empty() {
        return;
    }
    let st = crate::open_meshing::session_world(&app.session);
    let before = app.addins.overlays.len();
    app.addins.overlays.retain(|o| st.bodies.iter().any(|b| b.name == o.set.body && Arc::ptr_eq(&b.mesh(), &o.mesh)));
    if app.addins.overlays.len() != before {
        app.addins.overlay_counter += 1;
    }
}

/// The overlay sets drawn now: those of the add-in whose workspace is open.
fn shown_overlays(app: &SolveApp) -> impl Iterator<Item = &overlay::Overlay> {
    let active = workspace::active_addin(app);
    app.addins.overlays.iter().filter(move |o| Some(o.addin.as_str()) == active)
}

/// Changes whenever the sets drawn do (one is shown, replaced, cleared, or the workspace
/// changes); 0 while none is drawn.
pub(crate) fn overlay_generation(app: &SolveApp) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut any = false;
    for o in shown_overlays(app) {
        any = true;
        (&o.addin, &o.set.id, o.generation).hash(&mut h);
    }
    if any { h.finish() | 1 } else { 0 }
}

/// The shown sets' lines for a picture of the view (`view_scene`): a `SceneLine` per colour run.
pub(crate) fn overlay_scene_lines(app: &SolveApp) -> Vec<solidcraft_viewport::SceneLine> {
    shown_overlays(app)
        .flat_map(|o| o.runs.iter())
        .map(|run| {
            let [r, g, b] = overlay::colour(run.t);
            solidcraft_viewport::SceneLine {
                points: run.points.iter().map(|p| cad_values::Vec3::new(f64::from(p[0]), f64::from(p[1]), f64::from(p[2]))).collect(),
                color: solidcraft_viewport::Rgb(r, g, b),
                alpha: 1.0,
                width: f64::from(overlay::WIDTH),
                on_top: false,
                motion_slot: 0,
            }
        })
        .collect()
}

/// Appends the shown sets' lines to the scene: a line per colour run.
pub(crate) fn overlay_lines(app: &SolveApp, sc: &mut crate::gpu::GpuScene) {
    for o in shown_overlays(app) {
        let mut colours: std::collections::HashMap<[u8; 3], _> = std::collections::HashMap::new();
        for run in &o.runs {
            let rgb = overlay::colour(run.t);
            let index = *colours.entry(rgb).or_insert_with(|| sc.color([rgb[0], rgb[1], rgb[2], 255]));
            for w in run.points.windows(2) {
                if let (Some(a), Some(b)) = (w.first(), w.get(1)) {
                    sc.line(*a, *b, index, overlay::WIDTH, false);
                }
            }
        }
    }
}

/// Pumps every running add-in: design changes out, notifications in, queued intents, finished
/// requests.
pub(crate) fn tick(app: &mut SolveApp) {
    let mut messages = Vec::new();
    let mut field: Option<Option<Field>> = None;
    let mut overlay_changes: Vec<(String, String, Value)> = Vec::new();
    let mut recovered: Vec<String> = Vec::new();
    for (id, running) in app.addins.running.iter_mut() {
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
                            addin: id.clone(),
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
                Incoming::Notify { method, params } if method == overlay_wire::SHOW || method == overlay_wire::CLEAR => {
                    overlay_changes.push((id.clone(), method, params));
                }
                Incoming::Notify { method, params } if method == wire::SNAPSHOT => {
                    if let Ok(s) = serde_json::from_value::<Snapshot>(params)
                        && let Some((_, cache)) = running.modules.iter().find(|(d, _)| d.id == s.module)
                    {
                        accept(cache, s);
                    }
                }
                Incoming::Notify { method, params } if method == core::PROGRESS => {
                    let fraction = params.get("fraction").and_then(Value::as_f64).map(|f| format!(" {:.0} %", f * 100.0)).unwrap_or_default();
                    let message = params.get("message").and_then(Value::as_str).unwrap_or_default();
                    running.progress = Some(format!("{message}{fraction}"));
                }
                Incoming::Notify { method, params } if method == core::LOG => {
                    log::info!("{}: {}", running.name, params.get("message").and_then(Value::as_str).unwrap_or_default());
                }
                Incoming::Notify { .. } => {}
                Incoming::Health(Health::NotResponding(reason)) => {
                    running.unresponsive = Some(tr!("addins.not_responding", name = &running.name, reason = &format!("{reason:?}")));
                }
                Incoming::Health(Health::Responsive) => {
                    if running.unresponsive.take().is_some() {
                        recovered.push(id.clone());
                    }
                }
                Incoming::Refused { method } => log::warn!("{}: asked for {method}, which it was not granted", running.name),
                Incoming::Closed { reason } => {
                    let text = reason.unwrap_or_else(|| "it exited".into());
                    running.stopped = Some(tr!("addins.stopped_because", name = &running.name, reason = &text));
                    overlay_changes.push((id.clone(), overlay_wire::CLEAR.to_owned(), Value::Null));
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
                running.inflight.push((Req::Intent(decl.id.clone()), process.request(wire::INTENT, &wire_intent)));
            }
        }
        let mut still = Vec::new();
        for (req, pending) in running.inflight.drain(..) {
            let Some(result) = pending.try_take() else {
                still.push((req, pending));
                continue;
            };
            match (req, result) {
                (Req::Describe(module) | Req::Intent(module), Ok(v)) => {
                    let Some((_, cache)) = running.modules.iter().find(|(d, _)| d.id == module) else { continue };
                    let snapshot = serde_json::from_value::<wire::Applied>(v.clone())
                        .ok()
                        .and_then(|a| a.snapshot)
                        .or_else(|| serde_json::from_value::<Snapshot>(v).ok());
                    if let Some(s) = snapshot {
                        accept(cache, s);
                    }
                }
                (Req::Command(_), Ok(_)) => {}
                (Req::Command(title), Err(f)) => messages
                    .push((tr!("addins.command_failed", name = &running.name, command = &title, error = f.message()), f.class() == Class::Defect)),
                (_, Err(f)) => messages.push((tr!("addins.failed", name = &running.name, error = f.message()), f.class() == Class::Defect)),
            }
        }
        running.inflight = still;
        if running.command_running().is_none() {
            running.progress = None;
        }
    }
    for id in recovered {
        set_notes(app, &id, None, false);
    }
    if let Some(field) = field {
        app.addins.field = field;
    }
    for (id, method, params) in overlay_changes {
        let sent = app.addins.running.get(&id).map(|r| r.sent.bodies.clone()).unwrap_or_default();
        apply_overlay(&mut app.addins, &id, &method, params, &sent);
    }
    pump_sweeps(app);
    prune_overlays(app);
    for (text, error) in messages {
        app.set_status(text, error);
    }
}

/// Describes the open workspace's modules for its docked panels and hands their intents to the
/// modules. Called once per frame.
fn feed_panels(app: &mut SolveApp) {
    let presented = app.addins.bridge.0.try_borrow_mut().map(|mut b| std::mem::take(&mut b.presented)).unwrap_or_default();
    if !presented.is_empty() {
        let mut rt = std::mem::take(&mut app.ui_runtime);
        for described in &presented {
            let report = rt.dispatch_placement(app, described, &mut DockHost);
            for intent in report.stale {
                log::warn!("Stale add-in intent for {}", intent.node);
            }
        }
        app.ui_runtime = rt;
    }
    let Some(active) = app.addins.active.as_ref() else { return };
    let addin = active.addin.clone();
    let modules: Vec<String> = active.decl.panels.iter().map(|p| p.module.clone()).collect();
    let stopped = app.addins.running.get(&addin).and_then(|r| r.stopped.clone().or_else(|| r.unresponsive.clone()));
    let registered = app.addins.running.get(&addin).is_some_and(|r| r.stopped.is_none());
    for module in modules {
        let previous = app.addins.bridge.0.try_borrow().ok().and_then(|b| b.views.get(&module).and_then(|v| v.described.clone()));
        let described = if registered { app.ui_runtime.placement(app, &module, previous.as_ref()) } else { previous };
        if let Ok(mut b) = app.addins.bridge.0.try_borrow_mut() {
            let view = b.views.entry(module).or_default();
            view.described = described;
            if let Some(reason) = &stopped {
                view.note = Some(reason.clone());
                view.restart = true;
            }
        }
    }
    let trust = app.addins.bridge.0.try_borrow_mut().map(|mut b| std::mem::take(&mut b.trust)).unwrap_or(false);
    if trust && app.addins.settings.developer_addins {
        trust_this_build(app, &addin);
    }
    let restart = app.addins.bridge.0.try_borrow_mut().map(|mut b| std::mem::take(&mut b.restart)).unwrap_or(false);
    if restart {
        stop(app, &addin);
        launch(app, &addin);
        set_notes(app, &addin, Some(tr!("addins.restarting").into()), false);
    }
}

/// Idle add-ins stop after the grace period, unless a command is still running or the user
/// chose to keep them.
fn stop_idle(app: &mut SolveApp, ctx: &egui::Context) {
    let idle = app.addins.settings.idle();
    let due: Vec<String> = app
        .addins
        .running
        .iter()
        .filter(|(id, r)| {
            app.addins.settings.of(id).policy == Policy::WhenOpen
                && r.command_running().is_none()
                && r.left_at.is_some_and(|t| t.elapsed() >= idle)
                && workspace::active_addin(app) != Some(id.as_str())
        })
        .map(|(id, _)| id.clone())
        .collect();
    for id in due {
        log::info!("craft add-in {id}: idle, stopping");
        stop(app, &id);
    }
    // Woken again when the next idle add-in is due.
    let next = app
        .addins
        .running
        .iter()
        .filter(|(id, r)| app.addins.settings.of(id).policy == Policy::WhenOpen && r.command_running().is_none())
        .filter_map(|(_, r)| r.left_at.map(|t| idle.saturating_sub(t.elapsed())))
        .min();
    if let Some(wait) = next {
        ctx.request_repaint_after(wait + Duration::from_millis(50));
    }
}

/// The add-ins' frame: start, pump, feed the panels, idle out, and the background line.
pub(crate) fn show(app: &mut SolveApp, ctx: &egui::Context) {
    if app.addins.ctx.is_none() {
        app.addins.ctx = Some(ctx.clone());
    }
    ensure_scanned(app);
    upload_logos(app, ctx);
    poll_starting(app);
    if app.addins.settings.prewarm && app.viewport.context_menu.is_some() && matches!(app.menu.target, crate::context_menu::Target::Workspace) {
        let ids: Vec<String> = installed(app).iter().filter_map(|d| id_of(d).map(str::to_owned)).collect();
        for id in ids {
            if workspace::declaration(app, &id, None).is_some() {
                launch(app, &id);
            }
        }
    }
    workspace::retry_restore(app, ctx);
    tick(app);
    feed_panels(app);
    stop_idle(app, ctx);
    report_timing(app, false);
    show_jobs(app, ctx);
    show_legend(app, ctx);
    show_goals(app, ctx);
}

/// A line per add-in with a command running, with Stop: the solve goes on when the user leaves
/// the workspace.
/// The Goals table and chart, docked along the bottom of the view while the add-in's workspace
/// is open (not floating: it has the view's width and sits on its bottom edge).
fn show_goals(app: &mut SolveApp, ctx: &egui::Context) {
    let Some(id) = workspace::active_addin(app).map(str::to_owned) else { return };
    let Some(sw) = app.addins.sweeps.get(&id) else { return };
    if sw.plan.is_none() && !sw.active() && sw.end.as_ref().is_none_or(|e| e.message.is_none()) {
        return;
    }
    if sw.active() {
        ctx.request_repaint_after(Duration::from_millis(50));
    }
    let middle = app.viewport.layout.as_ref().map_or_else(|| ctx.content_rect(), |l| l.middle);
    let mut act = sweep::PanelAction::default();
    egui::Area::new(egui::Id::unique("craft-addin-goals"))
        .fixed_pos(egui::pos2(middle.left(), middle.bottom()))
        .pivot(egui::Align2::LEFT_BOTTOM)
        .show(ctx, |ui| {
            let frame = egui::Frame::popup(ui.style()).corner_radius(0.0).show(ui, |ui| {
                ui.set_width((middle.width() - 20.0).max(300.0));
                act = sweep::panel(ui, sw);
            });
            crate::scenario::publish_target("addin:goals-panel", frame.response.rect);
        });
    if act.stop {
        let process = app.addins.running.get_mut(&id).filter(|r| r.stopped.is_none());
        if let (Some(sw), Some(r)) = (app.addins.sweeps.get_mut(&id), process)
            && let Some(process) = r.sup.current()
        {
            let mut port = ProcPort { process, pending: &mut r.goal_pending };
            sw.stop(&mut port);
        } else if let Some(sw) = app.addins.sweeps.get_mut(&id) {
            sw.stop(&mut NoPort);
        }
    }
    if act.apply {
        apply_best(app, &id);
    }
    if let Some(text) = act.copy {
        ctx.copy_text(text);
    }
}

fn show_jobs(app: &mut SolveApp, ctx: &egui::Context) {
    let jobs: Vec<(String, String, u64)> = app
        .addins
        .running
        .iter()
        .filter_map(|(id, r)| {
            let (request, title) = r.command_running()?;
            let progress = r.progress.clone().unwrap_or_else(|| tr!("addins.working").into());
            Some((id.clone(), tr!("addins.job", name = &r.name, command = title, progress = &progress), request))
        })
        .collect();
    if jobs.is_empty() {
        return;
    }
    let mut cancel = None;
    let mut open = None;
    egui::Area::new(egui::Id::unique("craft-addin-jobs")).anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -48.0)).show(ctx, |ui| {
        egui::Frame::popup(ui.style()).show(ui, |ui| {
            for (id, text, request) in &jobs {
                ui.horizontal(|ui| {
                    ui.label(text);
                    let r = crate::ui_kit::button(ui, tr!("addins.stop"), crate::ui_kit::Button::Small);
                    crate::scenario::publish_target(&format!("addin:job-stop:{id}"), r.rect);
                    if r.clicked() {
                        cancel = Some((id.clone(), *request));
                    }
                    if workspace::active_addin(app) != Some(id.as_str())
                        && crate::ui_kit::button(ui, tr!("addins.show"), crate::ui_kit::Button::Small).clicked()
                    {
                        open = Some(id.clone());
                    }
                });
            }
        });
    });
    if let Some((id, request)) = cancel
        && let Some(p) = app.addins.running.get_mut(&id).and_then(|r| r.sup.current())
    {
        p.conn.cancel(request);
    }
    if let Some(id) = open
        && let Some(ws) = workspace::declaration(app, &id, None)
        && let Err(e) = crate::workspace::enter(app, &workspace::host_id(&id, &ws.id))
    {
        app.set_status(e, true);
    }
}

/// The colour ramp of the shown result, in the view's bottom-left corner.
/// The legends on screen: the result's on a body first, then the shown overlay sets' (each
/// `Own` set's, one per field and unit for the `Shared` ones).
pub(crate) fn legend_rows(app: &SolveApp) -> Vec<overlay::LegendRow> {
    let mut rows = Vec::new();
    if let Some(f) = shown_field(app) {
        rows.push(overlay::LegendRow {
            title: tr!("addins.result_on", result = &f.title, body = &f.body),
            unit: f.unit.clone(),
            low: f.low,
            high: f.high,
        });
    }
    rows.extend(overlay::legends(shown_overlays(app).map(|o| &o.set)));
    rows
}

fn show_legend(app: &SolveApp, ctx: &egui::Context) {
    let rows = legend_rows(app);
    if rows.is_empty() {
        return;
    }
    let corner = app.viewport.layout.as_ref().map_or_else(|| ctx.content_rect().left_bottom(), |l| l.middle.left_bottom());
    let up = 110.0 + 50.0 * (rows.len() - 1) as f32;
    egui::Area::new(egui::Id::unique("craft-addin-legend")).fixed_pos(corner + egui::vec2(16.0, -up)).interactable(false).show(ctx, |ui| {
        egui::Frame::popup(ui.style()).show(ui, |ui| {
            ui.set_width(270.0);
            for row in &rows {
                legend_bar(ui, &row.title, &row.unit, row.low, row.high);
            }
        });
    });
}

/// The colour ramp of an add-in result, low to high, as the viewport draws it (the
/// curvature colours' ramp: flat's colour at `low`, tight's at `high`).
fn legend_bar(ui: &mut egui::Ui, title: &str, unit: &str, low: f64, high: f64) {
    let col = |c: [f32; 3]| egui::Color32::from_rgb((c[0] * 255.0) as u8, (c[1] * 255.0) as u8, (c[2] * 255.0) as u8);
    ui.add_space(4.0);
    ui.strong(title);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width().min(260.0), 12.0), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let steps = 32;
    for i in 0..steps {
        let t = i as f32 / (steps - 1) as f32;
        let c = overlay::ramp(t);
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
    if v == 0.0 {
        return "0".into();
    }
    match v.abs() {
        a if a >= 1000.0 => format!("{v:.0}"),
        a if a >= 10.0 => format!("{v:.1}"),
        a if a >= 0.1 => format!("{v:.2}"),
        _ => format!("{v:.3e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenario::rect_of;
    use craft_addin::node;

    /// Three add-ins as the menu meets them: one with its icon and workspace, one blocked on this
    /// platform, one that declares no workspace.
    fn install_three(h: &mut crate::scenario::Harness) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("sc-addins-menu-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&root);
        let manifest = |id: &str, name: &str, extra: Value| {
            let mut m = json!({"id": id, "name": name, "version": "1.2.0", "description": format!("{name} does a thing. More words here."),
                "platforms": [{"os": "windows", "arch": "x86_64", "executable": "bin/x.exe"}], "requires": []});
            for (k, v) in extra.as_object().into_iter().flatten() {
                m[k] = v.clone();
            }
            serde_json::from_value::<craft_addin_host::Manifest>(m).unwrap()
        };
        let ws = json!([{"id": "study", "name": "Field", "ribbon": [
            {"name": "Setup", "groups": [{"name": "Study", "commands": [{"command": "stress", "title": "Stress", "icon": "mesh_body"}]}]},
            {"name": "Solve", "groups": [{"name": "Solve", "commands": [{"command": "solve", "title": "Solve", "icon": "timeline_play"}]}]}],
            "panels": []}]);
        let field = root.join("field");
        std::fs::create_dir_all(&field).unwrap();
        image::RgbaImage::from_pixel(64, 64, image::Rgba([40, 120, 220, 255])).save(field.join("icon.png")).unwrap();
        let available = |dir: &std::path::Path| Status::Available(LaunchSpec { executable: dir.join("bin/x.exe"), args: vec![], cwd: None, transports: vec![], scope: None, trust: None });
        let blocked = core::Code::PlatformUnsupported.failure("Blocked is not available here: no ARM build yet.");
        h.app.addins.found = vec![
            Discovered {
                dir: field.clone(),
                manifest: Some(manifest("field", "Field", json!({"workspaces": ws, "icon": "icon.png"}))),
                status: available(&field),
            },
            Discovered { dir: root.join("blocked"), manifest: Some(manifest("blocked", "Blocked", json!({}))), status: Status::Blocked(blocked) },
            Discovered { dir: root.join("bare"), manifest: Some(manifest("bare", "Bare", json!({}))), status: available(&root.join("bare")) },
        ];
        h.app.addins.logos = read_logos(&h.app.addins.found);
        h.frames(2);
        root
    }

    /// The meshes of the harness's bodies as the host sent them to an add-in, one revision each.
    fn sent(h: &crate::scenario::Harness, revision: u64) -> Vec<(String, u64, Arc<solidcraft_engine::geom::Mesh>)> {
        let st = crate::open_meshing::session_world(&h.app.session);
        st.bodies.iter().map(|b| (b.name.clone(), revision, b.mesh())).collect()
    }

    fn show(h: &mut crate::scenario::Harness, addin: &str, set: Value, revision: u64) {
        let bodies = sent(h, revision);
        apply_overlay(&mut h.app.addins, addin, overlay_wire::SHOW, set, &bodies);
    }

    /// The overlay's lines in the scene the viewport builds: the colours of the records the
    /// overlay's ramp could have drawn (its two ends and its middle), counted.
    fn drawn(h: &crate::scenario::Harness) -> (usize, usize, usize, usize) {
        let scene = crate::viewport::build_scene(&h.app).merged();
        let palette = scene.palette.clone();
        let want = [overlay::colour(Some(0.0)), overlay::colour(Some(1.0)), overlay::colour(Some(16.0 / 31.0)), overlay::colour(None)];
        let mut counts = [0usize; 4];
        for record in scene.lines.as_chunks::<{ crate::gpu::LINE_SIZE }>().0 {
            let word = |i: usize| u32::from_le_bytes([record[i * 4], record[i * 4 + 1], record[i * 4 + 2], record[i * 4 + 3]]);
            if word(7) != overlay::WIDTH.to_bits() {
                continue;
            }
            let Some(rgba) = palette.get(crate::gpu::PaletteIndex(word(6))) else { continue };
            if let Some(k) = want.iter().position(|w| w[..] == rgba[..3]) {
                counts[k] += 1;
            }
        }
        (counts[0], counts[1], counts[2], counts[3])
    }

    fn streamlines(n: usize) -> Value {
        let line = |y: f64| {
            (vec![[0.0, y, 25.0], [5.0, y, 25.0], [10.0, y, 25.0], [15.0, y, 25.0], [20.0, y, 25.0]], [0.0, 0.0, 10.0, 10.0, 10.0].map(Some).to_vec())
        };
        let lines: Vec<_> = (0..n).map(|k| line(2.0 + k as f64)).collect();
        overlay::tests::set_json("streamlines", "Block", 3, &lines, "shared")
    }

    fn harness_with_block() -> (crate::scenario::Harness, std::path::PathBuf) {
        let mut h = crate::scenario::Harness::new();
        h.app.home.open = false;
        h.call("ui.resize", json!({"width": 1400, "height": 900}));
        let root = install_three(&mut h);
        h.app.run("solid.box", json!({"length": 40, "width": 20, "height": 20, "body_name": "Block"})).unwrap();
        h.frames(2);
        (h, root)
    }

    /// M6: a finished goals run is docked along the bottom of the view while the workspace is
    /// open (table, chart, Apply best), and Apply best is one parameter change on the design.
    /// (The panel is egui, which only a window renders: the headless harness checks its place and
    /// its buttons; the shot is taken from the running app.)
    #[test]
    fn a_finished_run_is_docked_with_its_table_and_apply_best_is_one_parameter_change() {
        use sweep::tests::{Fake, drive, plan};
        let mut h = crate::scenario::Harness::new();
        h.app.home.open = false;
        h.call("ui.resize", json!({"width": 1400, "height": 900}));
        let root = install_three(&mut h);
        h.app.run("parameters.add", json!({"name": "t", "expression": "8 mm"})).unwrap();
        h.app.run("solid.box", json!({"length": 60, "width": 40, "height": "t", "corner": [0, 0, 0], "name": "Plate"})).unwrap();
        h.app.run("solid.box", json!({"length": "t", "width": 40, "height": 50, "corner": [0, 0, 0], "operation": "join"})).unwrap();
        h.frames(2);
        workspace::enter(&mut h.app, "addin:field/study").unwrap();
        let mut port = Fake::new(plan(json!({"values": [4.0, 5.0, 6.0, 8.0, 10.0]})));
        let mark = (h.app.session.undo.len(), h.app.session.redo.len());
        let mut run = sweep::Sweep::start("field", "g-1", h.app.session.scratch(), mark, &mut port);
        drive(&mut run, &mut port, &h.app.session);
        assert_eq!((run.rows.len(), run.end.as_ref().map(|e| e.status)), (5, Some(goals_wire::EndStatus::Done)));
        h.app.addins.sweeps.insert("field".into(), run);
        h.frames(3);
        let panel = rect_of("addin:goals-panel").expect("the Goals panel is drawn");
        let view = h.app.viewport.layout.as_ref().unwrap().middle;
        assert!(
            panel.width() > view.width() * 0.8 && (panel.bottom() - view.bottom()).abs() < 4.0,
            "{panel:?} along the view's bottom edge {view:?}"
        );
        assert!(rect_of("addin:goals-apply").is_some() && rect_of("addin:goals-copy").is_some() && rect_of("addin:goals-stop").is_none());
        // Apply best: one undo step, the parameter at its best value (5 mm: nearest the limit).
        let undo = h.app.session.undo.len();
        h.step(&json!({"click": {"handle": "addin:goals-apply"}})).unwrap();
        h.frames(2);
        assert_eq!(h.app.session.undo.len(), undo + 1);
        assert_eq!(h.app.session.doc.param("t").map(|p| p.expr.clone()).as_deref(), Some("5 mm"));
        assert!(h.app.addins.sweeps["field"].applied);
        // Left again: the panel is gone with the workspace.
        let _ = workspace::leave_best_effort(&mut h.app);
        h.frames(2);
        assert!(rect_of("addin:goals-panel").is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    /// M4 (host): a picked face gives the add-in a point with the surface's outward normal, and a
    /// set seeded from it (lines leaving 1.5 mm off the face, arrows on it) is drawn. Writes
    /// shots/74-m4-picked-seeds.png when `$SOLIDCRAFT_SCENARIO_SHOTS` is set.
    #[test]
    fn a_picked_face_gives_a_point_and_normal_that_seed_lines_and_arrows() {
        let (mut h, root) = harness_with_block();
        workspace::enter(&mut h.app, "addin:field/study").unwrap();
        let st = crate::open_meshing::session_world(&h.app.session);
        let block = st.bodies.iter().find(|b| b.name == "Block").unwrap();
        let mesh = block.mesh();
        // The top face is the one whose points are at z = 20: pick the triangle faces by position.
        let top = (0..mesh.triangles.len())
            .find(|t| mesh.triangles[*t].iter().all(|i| (mesh.positions[*i as usize].z - 20.0).abs() < 1e-9))
            .map(|t| mesh.tri_face[t])
            .expect("a top face");
        let pick = pick_point("Block", top, &mesh, [20.0, 10.0, 20.0]).unwrap();
        assert_eq!((pick.body.as_str(), pick.face, pick.position), ("Block", Some(top), [20.0, 10.0, 20.0]));
        assert!(pick.normal[2] > 0.99 && pick.normal[0].abs() < 1e-9, "outward normal of the top: {:?}", pick.normal);
        assert_eq!(design::Selection { faces: Vec::new(), points: vec![pick.clone()] }.check(), Ok(()));
        // An unknown face is no pick.
        assert!(pick_point("Block", 99, &mesh, [0.0; 3]).is_none());
        // Seeded the way the add-in does: along +normal for a free-stream body, in a fan downstream.
        let lines: Vec<(Vec<[f64; 3]>, Vec<Option<f64>>)> = (0..9)
            .map(|k| {
                let spread = (k as f64 - 4.0) * 1.6;
                let p: Vec<[f64; 3]> = (0..=30)
                    .map(|i| {
                        let t = i as f64;
                        [
                            pick.position[0] - 15.0 + t,
                            pick.position[1] + spread * t / 30.0,
                            pick.position[2] + 1.5 * pick.normal[2] + 0.12 * t * (1.0 - 0.8 * (t / 30.0)),
                        ]
                    })
                    .collect();
                (p, (0..=30).map(|i| Some(2.0 + 7.0 * f64::from(i) / 30.0)).collect())
            })
            .collect();
        show(&mut h, "field", overlay::tests::set_json("streamlines", "Block", 3, &lines, "shared"), 3);
        let arrows: Vec<f64> = (0..30).flat_map(|i| [4.0 + (i % 10) as f64 * 3.5, 4.0 + (i / 10) as f64 * 6.0, 20.0]).collect();
        let dirs: Vec<f64> = (0..30).flat_map(|i| [1.0 + (i % 10) as f64 * 0.3, 0.0, 0.0]).collect();
        let mut vectors = overlay::tests::set_json("vectors", "Block", 3, &[], "shared");
        vectors["glyphs"] = json!([{"shape": "arrow", "positions": arrows, "directions": dirs, "scale": 2.0,
            "fields": [{"name": "speed", "values": (0..30).map(|i| Some(1.0 + (i % 10) as f64 * 0.8)).collect::<Vec<_>>()}]}]);
        show(&mut h, "field", vectors, 3);
        h.frames(3);
        let (low, high, middle, _) = drawn(&h);
        assert!(low + high + middle > 0, "lines and arrows are in the scene");
        assert_eq!(h.app.addins.overlays.len(), 2);
        if let Some(dir) = solidcraft_engine::geom::env::var("SCENARIO_SHOTS") {
            if solidcraft_engine::capture::installed().is_none() {
                solidcraft_engine::capture::install(Arc::new(|scene, cam, w, h| {
                    let (rgba, renderer) = solidcraft_gpu::env::headless_rgba(scene, cam, w, h)?;
                    Ok(solidcraft_engine::capture::Picture { rgba, renderer })
                }));
            }
            h.call("ui.camera", json!({"yaw": 0.7, "pitch": 0.55, "fit": true}));
            h.frames(2);
            let path = std::path::Path::new(&dir).join("74-m4-picked-seeds.png");
            let r = h.call("ui.render", json!({"path": path.to_string_lossy(), "width": 1000, "height": 700}));
            assert_eq!(r["ok"], true, "{r}");
        }
        let _ = workspace::leave_best_effort(&mut h.app);
        let _ = std::fs::remove_dir_all(root);
    }

    /// M2: an add-in's lines arrive as colour runs (the ramp's ends for the ends of the field),
    /// only while its workspace is open and for the revision it was computed on, and go on
    /// overlay.clear, with the add-in's exit, and when the design changes.
    #[test]
    fn overlay_lines_are_colour_runs_shown_only_in_their_workspace_and_cleared() {
        let (mut h, root) = harness_with_block();
        let none = drawn(&h);
        workspace::enter(&mut h.app, "addin:field/study").unwrap();
        h.frames(2);
        assert_eq!(overlay_generation(&h.app), 0, "nothing shown yet");
        // Two lines of five points: values 0, 0, 10, 10, 10 make a run at each end of the ramp
        // and one in the middle bucket (5), so per line one low segment, one middle, two high.
        show(&mut h, "field", streamlines(2), 3);
        h.frames(2);
        assert_ne!(overlay_generation(&h.app), 0);
        let (low, high, middle, grey) = drawn(&h);
        assert_eq!((low - none.0, high - none.1, middle - none.2, grey - none.3), (2, 4, 2, 0), "segments by colour");
        // The legend is one shared row, the field's ends.
        let rows = legend_rows(&h.app);
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].low, rows[0].high, rows[0].unit.as_str()), (0.0, 10.0, "m/s"));
        // Another revision, and a set that does not check, show nothing and change nothing.
        let generation = overlay_generation(&h.app);
        show(&mut h, "field", overlay::tests::set_json("old", "Block", 99, &[], "own"), 3);
        let mut bad = streamlines(1);
        bad["color_by"] = json!("pressure");
        show(&mut h, "field", bad, 3);
        assert_eq!((overlay_generation(&h.app), h.app.addins.overlays.len()), (generation, 1));
        // A set with the same id replaces itself.
        show(&mut h, "field", streamlines(3), 3);
        assert_eq!(h.app.addins.overlays.len(), 1);
        h.frames(2);
        assert_eq!(drawn(&h).1 - none.1, 6);
        // Leaving the workspace hides it; coming back shows it; another add-in's sets stay out.
        show(&mut h, "other", streamlines(1), 3);
        let _ = workspace::leave_best_effort(&mut h.app);
        h.frames(2);
        assert_eq!(overlay_generation(&h.app), 0);
        assert_eq!(drawn(&h), none, "hidden outside the workspace");
        workspace::enter(&mut h.app, "addin:field/study").unwrap();
        h.frames(2);
        assert_eq!(drawn(&h).1 - none.1, 6, "the other add-in's set is not drawn here");
        // overlay.clear {id}, then {} (all of this add-in's, not another's).
        let bodies = sent(&h, 3);
        apply_overlay(&mut h.app.addins, "field", overlay_wire::SHOW, overlay::tests::set_json("b", "Block", 3, &[], "own"), &bodies);
        apply_overlay(&mut h.app.addins, "field", overlay_wire::CLEAR, json!({"id": "streamlines"}), &bodies);
        assert_eq!(h.app.addins.overlays.iter().filter(|o| o.addin == "field").map(|o| o.set.id.as_str()).collect::<Vec<_>>(), ["b"]);
        apply_overlay(&mut h.app.addins, "field", overlay_wire::SHOW, streamlines(1), &bodies);
        apply_overlay(&mut h.app.addins, "field", overlay_wire::CLEAR, json!({}), &bodies);
        assert_eq!(h.app.addins.overlays.iter().map(|o| o.addin.as_str()).collect::<Vec<_>>(), ["other"]);
        // The add-in exiting takes its sets with it.
        show(&mut h, "field", streamlines(1), 3);
        stop(&mut h.app, "field");
        assert_eq!(h.app.addins.overlays.iter().map(|o| o.addin.as_str()).collect::<Vec<_>>(), ["other"]);
        // A design change (the body goes) drops the sets computed on it.
        h.app.run("edit.undo", json!({})).unwrap();
        tick(&mut h.app);
        assert!(h.app.addins.overlays.is_empty(), "{:?}", h.app.addins.overlays.len());
        let _ = workspace::leave_best_effort(&mut h.app);
        let _ = std::fs::remove_dir_all(root);
    }

    /// The host negotiates `overlay@0` as a capability it serves, beside design and values.
    #[test]
    fn the_host_offers_overlay() {
        let info = host_info(TrustPolicy::off(), None);
        assert!(info.offers.iter().any(|o| o.name == overlay_wire::OVERLAY && o.major == overlay_wire::MAJOR));
    }

    /// A set over the 20 thousand line cap draws within it in the scene.
    #[test]
    fn an_overlay_over_the_line_cap_draws_within_it() {
        let (mut h, root) = harness_with_block();
        let none = drawn(&h);
        workspace::enter(&mut h.app, "addin:field/study").unwrap();
        let values: Vec<Option<f64>> = (0..250_000).map(|i| Some(if i % 2 == 0 { 0.0 } else { 10.0 })).collect();
        let points: Vec<[f64; 3]> = (0..250_000).map(|i| [i as f64 * 1e-4, 5.0, 25.0]).collect();
        show(&mut h, "field", overlay::tests::set_json("dense", "Block", 3, &[(points, values)], "own"), 3);
        let o = h.app.addins.overlays.first().expect("the set is shown");
        assert!(o.runs.len() <= overlay::MAX_LINES, "{} runs", o.runs.len());
        h.frames(2);
        let (low, high, middle, grey) = drawn(&h);
        let segments = (low - none.0) + (high - none.1) + (middle - none.2) + (grey - none.3);
        assert!(segments > 0 && segments <= overlay::MAX_SEGMENTS, "{segments} segments");
        let _ = workspace::leave_best_effort(&mut h.app);
        let _ = std::fs::remove_dir_all(root);
    }

    /// The picture of a fake add-in's lines over a block, into `$SOLIDCRAFT_SCENARIO_SHOTS`
    /// (shots/73-m2-overlay-lines.png) when that is set.
    #[test]
    fn a_fake_addins_lines_are_drawn_over_the_body() {
        let (mut h, root) = harness_with_block();
        workspace::enter(&mut h.app, "addin:field/study").unwrap();
        // Streamlines bending round the middle of the 40 x 20 x 20 block's top, values rising along them.
        let lines: Vec<(Vec<[f64; 3]>, Vec<Option<f64>>)> = (0..9)
            .map(|k| {
                let y = 2.0 + 2.0 * k as f64;
                let p: Vec<[f64; 3]> = (0..=40)
                    .map(|i| [i as f64, y, 21.5 + 2.5 * (-((i as f64 - 20.0) / 8.0).powi(2)).exp() * (1.0 - (y - 10.0).abs() / 12.0)])
                    .collect();
                let v = (0..=40).map(|i| Some(4.0 + 6.0 * (-((i as f64 - 20.0) / 10.0).powi(2)).exp() * (1.0 - (y - 10.0).abs() / 14.0))).collect();
                (p, v)
            })
            .collect();
        show(&mut h, "field", overlay::tests::set_json("streamlines", "Block", 3, &lines, "shared"), 3);
        h.frames(3);
        assert!(overlay_generation(&h.app) != 0);
        let (low, high, middle, _) = drawn(&h);
        assert!(low + high + middle > 0, "the lines are in the scene");
        // The picture's scene has the same runs as SceneLines, in the ramp's colours.
        let scene = crate::control::view_scene(&h.app, solidcraft_engine::view::Guides { grid: false, axes: false }).unwrap();
        let runs: usize = h.app.addins.overlays.iter().map(|o| o.runs.len()).sum();
        let ramp_ends = [overlay::colour(Some(0.0)), overlay::colour(Some(1.0))];
        let drawn_runs = scene.lines.iter().filter(|l| l.width == f64::from(overlay::WIDTH) && l.points.len() >= 2).count();
        assert_eq!(drawn_runs, runs, "a SceneLine per colour run");
        assert!(scene.lines.iter().any(|l| ramp_ends.contains(&[l.color.0, l.color.1, l.color.2])));
        if let Some(dir) = solidcraft_engine::geom::env::var("SCENARIO_SHOTS") {
            if solidcraft_engine::capture::installed().is_none() {
                solidcraft_engine::capture::install(Arc::new(|scene, cam, w, h| {
                    let (rgba, renderer) = solidcraft_gpu::env::headless_rgba(scene, cam, w, h)?;
                    Ok(solidcraft_engine::capture::Picture { rgba, renderer })
                }));
            }
            let path = std::path::Path::new(&dir).join("73-m2-overlay-lines.png");
            let r = h.call("ui.render", json!({"path": path.to_string_lossy(), "width": 1000, "height": 700}));
            assert_eq!(r["ok"], true, "{r}");
        }
        let _ = workspace::leave_best_effort(&mut h.app);
        let _ = std::fs::remove_dir_all(root);
    }

    /// every row under the workspace menu is the same large row, Add more too.
    /// an add-in that failed or is blocked is not in the menu at all (Preferences >
    /// Add-ins shows it with its reason); working ones follow the built-ins, FieldCraft first,
    /// then "Add more...".
    #[test]
    fn every_workspace_menu_row_is_one_height_with_failed_addins_left_out() {
        let mut h = crate::scenario::Harness::new();
        h.app.preferences.workspace_follows_view = false;
        h.call("ui.resize", json!({"width": 1200, "height": 1000}));
        let root = install_three(&mut h);
        // FieldCraft is scanned after another working add-in and must still come first.
        let mut fieldcraft = h.app.addins.found[0].clone();
        let manifest = fieldcraft.manifest.as_mut().unwrap();
        (manifest.id, manifest.name) = ("fieldcraft".into(), "FieldCraft".into());
        manifest.workspaces[0].name = "FieldCraft".into();
        h.app.addins.found.push(fieldcraft);
        h.app.addins.logos = read_logos(&h.app.addins.found);
        h.frames(2);
        assert!(logo(&h.app, "field").is_some(), "the add-in's own icon is uploaded");
        let list = crate::context_menu::items(&h.app, &crate::context_menu::Target::Workspace);
        let rows: Vec<_> = list.iter().filter(|i| i.id.starts_with("ui.addins.")).collect();
        let labels: Vec<&str> = rows.iter().map(|r| &*r.label).collect();
        assert_eq!(labels, ["FieldCraft", "Field", "Add more..."], "no blocked or workspace-less add-in; FieldCraft first, Add more right after");
        assert!(rows.iter().all(|r| r.enabled), "nothing is greyed any more");
        assert!(rows.iter().all(|r| r.detail.as_ref().is_some_and(|d| d.lines.len() == 2)), "two lines each, as Design's row");
        assert_eq!(rows[1].detail.as_ref().unwrap().lines, ["Field does a thing", "Setup · Solve"]);
        assert!(rows[..2].iter().all(|r| r.icon.is_empty()), "drawn with their own icon, not a kit name");
        h.step(&json!({"click": {"handle": "ribbon:workspace"}})).unwrap();
        let heights: Vec<f32> = [
            "workspace:menu:design",
            "workspace:menu:render",
            "workspace:menu:addin:fieldcraft",
            "workspace:menu:addin:field",
            "workspace:menu:add_more",
        ]
        .iter()
        .map(|name| rect_of(name).unwrap_or_else(|| panic!("{name} drawn")).height())
        .collect();
        assert!(heights.iter().all(|height| (height - crate::ui_kit::ItemDetail::row_height(2)).abs() <= 0.5), "{heights:?}");
        for hidden in ["blocked", "bare"] {
            assert!(rect_of(&format!("workspace:menu:addin:{hidden}")).is_none(), "{hidden} is not in the menu");
        }
        let _ = std::fs::remove_dir_all(root);
    }

    /// what the menu leaves out stays on Preferences > Add-ins with its reason.
    #[test]
    fn the_addins_page_keeps_the_failed_ones_with_their_reason() {
        let mut h = crate::scenario::Harness::new();
        h.app.home.open = false;
        h.call("ui.resize", json!({"width": 1600, "height": 1200}));
        let root = install_three(&mut h);
        let reply = h.call("ui.prefs", json!({"open": "Add-ins"}));
        assert!(reply["error"].is_null(), "{reply}");
        h.frames(4);
        assert!(h.widget("Blocked is not available here: no ARM build yet.").is_some(), "the blocked add-in's reason");
        assert!(h.widget("Bare has no workspace to open.").is_some(), "the workspace-less add-in's reason");
        let _ = std::fs::remove_dir_all(root);
    }

    /// the Add-ins page is the Plugins page's layout: the kit's plugin card per
    /// add-in (icon tile, title, Enabled, Show in folder), status chip and actions inside it.
    #[test]
    fn the_addins_page_uses_the_plugin_cards() {
        let mut h = crate::scenario::Harness::new();
        h.app.home.open = false;
        h.call("ui.resize", json!({"width": 1600, "height": 1200}));
        let root = install_three(&mut h);
        let reply = h.call("ui.prefs", json!({"open": "Add-ins"}));
        assert!(reply["error"].is_null(), "{reply}");
        h.frames(4);
        for id in ["field", "blocked", "bare"] {
            for part in [
                format!("prefs:plugin:{id}:icon"),
                format!("prefs:plugin:{id}:title"),
                format!("prefs:addin:{id}:card"),
                format!("prefs:addin:{id}:state"),
            ] {
                assert!(rect_of(&part).is_some(), "{part}");
            }
        }
        let cards: Vec<_> = ["field", "blocked", "bare"].iter().map(|id| rect_of(&format!("prefs:addin:{id}:card")).unwrap()).collect();
        assert!(cards.windows(2).all(|pair| pair[0].bottom() < pair[1].top() && (pair[0].width() - pair[1].width()).abs() < 0.5));
        assert!(h.widget("Not available here").is_some() && h.widget("Show add-ins folder").is_some());
        let _ = std::fs::remove_dir_all(root);
    }

    /// The add-in workspace's tab row is Design's (same pills and height), its icon on the
    /// workspace button.
    #[test]
    fn an_addin_workspace_uses_designs_tab_row() {
        let mut h = crate::scenario::Harness::new();
        h.app.home.open = false;
        h.call("ui.resize", json!({"width": 1600, "height": 1000}));
        let root = install_three(&mut h);
        h.frames(2);
        let design = solidcraft_ui_registry::rects("toolbar_tab:").first().map(|(_, r)| *r).expect("Design's tabs");
        workspace::enter(&mut h.app, "addin:field/study").unwrap();
        h.frames(3);
        let setup = rect_of("addin:tab_rect:Setup").expect("the add-in's tab drawn by the ribbon's tab row");
        assert!((setup.height() - design.height()).abs() <= 0.5 && (setup.top() - design.top()).abs() <= 0.5, "{setup:?} vs {design:?}");
        assert!(rect_of("addin:tab_rect:Solve").is_some_and(|solve| solve.left() > setup.right() - 0.5));
        assert!(crate::addin_workspace_logo(&h.app).is_some());
        h.step(&json!({"click": {"handle": "addin:tab:Solve"}})).unwrap();
        assert_eq!(h.app.addins.active.as_ref().map(|a| a.tab), Some(1));
        let _ = workspace::leave_best_effort(&mut h.app);
        let _ = std::fs::remove_dir_all(root);
    }

    /// An L bracket whose plate thickness is the parameter `t` (bracket stand-in for M0).
    fn m0_bracket() -> solidcraft_engine::Session {
        let mut s = solidcraft_engine::Session::default();
        let run = |s: &mut solidcraft_engine::Session, id: &str, p: Value| s.execute(id, &p).unwrap_or_else(|e| panic!("{id}: {e}"));
        run(&mut s, "parameters.add", json!({"name": "t", "expression": "8 mm"}));
        run(&mut s, "solid.box", json!({"length": 60, "width": 40, "height": "t", "corner": [0, 0, 0], "name": "Plate"}));
        run(&mut s, "solid.box", json!({"length": "t", "width": 40, "height": 50, "corner": [0, 0, 0], "operation": "join"}));
        s
    }

    /// A straight tube swept along a 300 mm path; its bore is the parameter `d` (duct stand-in).
    fn m0_duct() -> solidcraft_engine::Session {
        let mut s = solidcraft_engine::Session::default();
        let run = |s: &mut solidcraft_engine::Session, id: &str, p: Value| s.execute(id, &p).unwrap_or_else(|e| panic!("{id}: {e}"));
        run(&mut s, "parameters.add", json!({"name": "d", "expression": "20 mm"}));
        run(&mut s, "sketch.create", json!({"plane": "XY", "name": "Profile"}));
        run(&mut s, "sketch.circle.center", json!({"center": [0, 0], "radius": "d/2 + 2"}));
        run(&mut s, "sketch.circle.center", json!({"center": [0, 0], "radius": "d/2"}));
        run(&mut s, "sketch.finish", json!({}));
        run(&mut s, "sketch.create", json!({"plane": "XY", "name": "Path"}));
        run(&mut s, "sketch.options", json!({"sketch_3d": true}));
        let wire = run(&mut s, "sketch.line3d", json!({"points": [[0, 0, 0], [0, 0, 300]]}))["curves"][0].as_str().unwrap_or("w1").to_owned();
        run(&mut s, "sketch.finish", json!({}));
        run(&mut s, "solid.sweep", json!({"sketch": "Profile", "path_sketch": "Path", "path": [wire], "name": "Duct"}));
        s
    }

    /// One goals trial point as the host loop runs it: a copy with its own stop flag, the
    /// parameter changed, failed features read through the sweep's `rebuild_regression`, then the
    /// placed world and the wire bodies. Returns the bodies sent, or why the point failed.
    fn m0_point(mut trial: solidcraft_engine::Session, real: &solidcraft_engine::Session, name: &str, value: f64) -> Result<usize, String> {
        let flag = trial.stop_token();
        flag.within(|| trial.execute("parameters.change", &json!({"changes": {name: value}}))).map_err(|e| e.to_string())?;
        if let Some(why) = real.rebuild_regression(&trial) {
            return Err(why);
        }
        let world = crate::open_meshing::session_world(&trial);
        let bodies: Vec<_> = world.bodies.iter().filter(|b| b.is_closed()).filter_map(|b| wire_body(b, &b.mesh(), 1)).collect();
        if bodies.is_empty() { Err("no closed body".into()) } else { Ok(bodies.len()) }
    }

    /// Goals M0 (RESULTS-GOALS.md section 7): the rebuild of a trial copy runs on a worker while
    /// the window thread keeps drawing, a failed rebuild is a failed point, and the copy's own
    /// stop flag stops an in-flight rebuild. Prints the timings (run with --nocapture).
    #[test]
    fn goals_m0_worker_rebuilds_leave_the_window_thread_free_and_stop_with_their_own_flag() {
        let mut h = crate::scenario::Harness::new();
        h.frames(2);
        for (label, real, name, values, bad) in
            [("bracket", m0_bracket(), "t", [4.0, 6.0, 8.0, 10.0, 12.0], 0.0), ("duct", m0_duct(), "d", [12.0, 16.0, 20.0, 24.0, 28.0], -6.0)]
        {
            // The copy is made on the window thread (as `browser_links` does) and moved to the worker.
            let t0 = Instant::now();
            let copies: Vec<_> = values.iter().map(|_| real.scratch_with_own_stop()).collect();
            let copy_ms = t0.elapsed().as_secs_f64() * 1e3 / values.len() as f64;
            let (tx, rx) = mpsc::channel();
            let started = Instant::now();
            let worker = std::thread::spawn({
                let real = real.scratch();
                move || {
                    for (trial, value) in copies.into_iter().zip(values) {
                        let at = Instant::now();
                        let result = m0_point(trial, &real, name, value);
                        let _ = tx.send((value, at.elapsed().as_secs_f64() * 1e3, result));
                    }
                }
            });
            let (mut frames, mut worst, mut points) = (0, 0.0f64, Vec::new());
            while points.len() < values.len() {
                let at = Instant::now();
                h.frames(1);
                worst = worst.max(at.elapsed().as_secs_f64() * 1e3);
                frames += 1;
                while let Ok(p) = rx.try_recv() {
                    points.push(p);
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            worker.join().unwrap();
            let total_ms = started.elapsed().as_secs_f64() * 1e3;
            assert!(points.iter().all(|(_, _, r)| r.is_ok()), "{label}: {points:?}");
            assert!(frames >= 3 && worst < 500.0, "{label}: the window thread kept drawing ({frames} frames, worst {worst:.0} ms)");
            let each: Vec<String> = points.iter().map(|(v, ms, _)| format!("{v}: {ms:.0} ms")).collect();
            println!(
                "M0 {label}: scratch copy {copy_ms:.1} ms (window thread), rebuild+world+wire per point [{}], {frames} frames drawn meanwhile, worst frame {worst:.0} ms, total {total_ms:.0} ms",
                each.join(", ")
            );
            // A rebuild that fails is a failed point, not a crash.
            let failed = m0_point(real.scratch_with_own_stop(), &real, name, bad);
            assert!(failed.is_err(), "{label} at {bad}: {failed:?}");
            println!("M0 {label}: {name} = {bad} -> failed point: {}", failed.unwrap_err());
        }
        // With M0_BRACKET=<path to bracket.solidcraft>: time the demo bracket's own parameters too.
        if let Ok(path) = std::env::var("M0_BRACKET") {
            let mut real = solidcraft_engine::Session::default();
            real.execute("doc.open", &json!({"path": path})).unwrap_or_else(|e| panic!("open {path}: {e}"));
            let list = real.execute("parameters.list", &json!({})).unwrap_or_default();
            let all: Vec<(String, f64)> = list["parameters"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| Some((p["name"].as_str()?.to_owned(), p["value"].as_f64()?)))
                .collect();
            println!("M0 demo bracket: {} parameters", all.len());
            for (name, value) in all.iter().take(4) {
                for f in [0.8, 1.2] {
                    let at = Instant::now();
                    let r = m0_point(real.scratch_with_own_stop(), &real, name, value * f);
                    println!("M0 demo bracket: {name} {value} -> {:.3}: {} ms, {r:?}", value * f, at.elapsed().as_millis());
                }
            }
        }
        // Tripping the copy's own flag ends an in-flight rebuild; the real design is untouched.
        let real = m0_duct();
        let mut trial = real.scratch_with_own_stop();
        let flag = trial.stop_token();
        let done = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let worker = std::thread::spawn({
            let (done, flag_in_worker, base) = (done.clone(), flag.clone(), real.scratch());
            move || {
                for i in 0..5000 {
                    let d = if i % 2 == 0 { 16.0 } else { 24.0 };
                    let changed = flag_in_worker.within(|| trial.execute("parameters.change", &json!({"changes": {"d": d}})));
                    // A stopped kernel call is an error like any other: a failed feature, not an Err.
                    if let Some(why) = changed.err().map(|e| e.to_string()).or_else(|| base.rebuild_regression(&trial)) {
                        return (i, Some(why));
                    }
                    done.store(i + 1, std::sync::atomic::Ordering::SeqCst);
                }
                (5000, None)
            }
        });
        while done.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        let tripped = Instant::now();
        flag.stop();
        let (rebuilds, ended) = worker.join().unwrap();
        let stop_ms = tripped.elapsed().as_secs_f64() * 1e3;
        println!(
            "M0 stop: tripped after {} rebuilds, worker ended {stop_ms:.0} ms later: {rebuilds} rebuilds, {ended:?}",
            done.load(std::sync::atomic::Ordering::SeqCst)
        );
        assert!(ended.is_some() && rebuilds < 5000, "the worker's rebuilds stopped: {rebuilds} {ended:?}");
        assert!(!real.stop_token().is_stopped(), "the real design is not stopped");
    }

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
        // The refusal is a catalog sentence: without the catalog it would be its bare id.
        crate::i18n::install();
        let cache = Arc::new(Mutex::new(Cache::default()));
        let snap = |seq, root: Value| Snapshot { module: "echo.panel".into(), instance: 1, seq, root };
        accept(&cache, snap(5, node::body("echo.panel", "new")));
        accept(&cache, snap(3, node::body("echo.panel", "old")));
        let text = |c: &Cache| serde_json::to_value(c.root.as_ref().unwrap()).unwrap()["kind"]["text"]["text"]["user"].clone();
        assert_eq!(text(&cache.lock().unwrap()), json!("new"));
        accept(&cache, snap(6, json!({"id": "echo.panel", "kind": {"canvas": {}}})));
        let c = cache.lock().unwrap();
        assert!(c.root.is_none());
        assert!(c.problem.as_deref().unwrap().contains("canvas"), "{:?}", c.problem);
    }
}
