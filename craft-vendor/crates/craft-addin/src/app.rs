//! [`App`]: the shortest way to write an add-in. DRAFT: protocol major 0.
//!
//! `App` implements [`Addin`] from closures. Each command or request handler takes a typed
//! parameter struct and returns a typed result (or a [`Failure`]); the SDK turns bad parameters
//! into a `core.bad_params` Refusal and a panic into a Defect. State lives in one value of your
//! own type that every handler receives as `&mut S`.
//!
//! Anything `App` does not cover (a goals-style capability with its own methods, say) is still
//! available by implementing [`Addin`] directly; `App` adds no behaviour to the wire protocol.

use serde::Serialize;
use serde::de::DeserializeOwned;

use craft_channel::commands::CommandSpec;
use craft_channel::message::Failure;
use craft_channel::message::core::{self, Product, Ready, Requirement};
use craft_channel::ui::ModuleDecl;
use craft_channel::workspace::Workspace;

use crate::{Addin, Context, Value, json, requirement};

type Handler<S> = Box<dyn FnMut(&mut S, &Context, Value) -> Result<Value, Failure> + Send>;
type Describe<S> = Box<dyn Fn(&S) -> Value + Send>;
type OnIntent<S> = Box<dyn FnMut(&mut S, &Context, &str, &str, &Value, &str) -> Result<(), Failure> + Send>;
type OnNotify<S> = Box<dyn FnMut(&mut S, &Context, Value) + Send>;
type OnReady<S> = Box<dyn FnMut(&mut S, &Ready) + Send>;

/// One command the add-in offers in the host's catalog (`addin-commands.list`).
#[derive(Debug, Clone)]
pub struct Command(CommandSpec);

impl Command {
    /// `name` is lowercase with hyphens or underscores; the host lists it as `<addin id>.<name>`.
    pub fn new(name: &str, title: &str, description: &str) -> Self {
        Self(CommandSpec {
            name: name.to_owned(),
            title: title.to_owned(),
            description: description.to_owned(),
            params: json!({"type": "object"}),
            cancellable: false,
        })
    }

    /// A JSON Schema of the parameters, shown to the catalog and to agents.
    pub fn params_schema(mut self, schema: Value) -> Self {
        self.0.params = schema;
        self
    }

    /// Long work: the host shows progress and a Stop button. The handler polls
    /// [`Context::cancelled`] and returns [`crate::stopped`].
    pub fn cancellable(mut self) -> Self {
        self.0.cancellable = true;
        self
    }
}

struct Panel<S> {
    decl: ModuleDecl,
    describe: Describe<S>,
}

/// An add-in built from closures. See the crate-level example.
pub struct App<S> {
    product: Product,
    /// Built by `init` once the host has said `core.ready`, so start-up work (a model, a thread
    /// pool) happens after `serve()` has connected and never before it.
    state: Option<S>,
    init: Option<Box<dyn FnOnce() -> S + Send>>,
    requires: Vec<Requirement>,
    optional: Vec<Requirement>,
    commands: Vec<(CommandSpec, Handler<S>)>,
    requests: Vec<(String, Handler<S>)>,
    notifies: Vec<(String, OnNotify<S>)>,
    panels: Vec<Panel<S>>,
    workspaces: Vec<Workspace>,
    intent: Option<OnIntent<S>>,
    ready: Option<OnReady<S>>,
}

/// Parameters of a command or request as the handler's type. A missing or `null` params object
/// is read as `{}`, so a handler whose fields all have defaults accepts both.
fn parse<P: DeserializeOwned>(params: Value, what: &str) -> Result<P, Failure> {
    let params = if params.is_null() { json!({}) } else { params };
    serde_json::from_value(params)
        .map_err(|e| core::Code::BadParams.failure(format!("The parameters of {what} are not valid.")).with_detail(e.to_string()))
}

fn no_state() -> Failure {
    core::Code::Protocol.failure("The add-in was asked to work before core.ready.")
}

fn encode<R: Serialize>(r: R) -> Result<Value, Failure> {
    serde_json::to_value(r).map_err(|e| core::Code::Internal.failure("The result could not be encoded.").with_detail(e.to_string()))
}

impl<S: Send + 'static> App<S> {
    /// `id` is the add-in's id (lowercase letters, digits, hyphens; the same as in `addin.json`).
    ///
    /// `init` builds the state. It runs **after** [`App::serve`] has connected and the host has sent
    /// `core.ready`, not here: loading a model or starting threads belongs in `init`, never in `main`
    /// before `serve()` (the host waits 10 s for the handshake, and `serve()` must run before the
    /// add-in has other threads). Pass `State::default` or a closure.
    pub fn new(id: &str, name: &str, version: &str, init: impl FnOnce() -> S + Send + 'static) -> Self {
        Self {
            product: Product { id: id.to_owned(), name: name.to_owned(), version: version.to_owned() },
            state: None,
            init: Some(Box::new(init)),
            requires: Vec::new(),
            optional: Vec::new(),
            commands: Vec::new(),
            requests: Vec::new(),
            notifies: Vec::new(),
            panels: Vec::new(),
            workspaces: Vec::new(),
            intent: None,
            ready: None,
        }
    }

    /// A capability the add-in cannot work without besides `core`, `ui`, `addin-commands` and
    /// `workspace`, which are added for you when you use them (`design`, `values`, `overlay`...).
    /// It must also be in `addin.json`'s `requires`.
    pub fn requires(mut self, name: &str, major: u32, minor: u32) -> Self {
        self.requires.push(requirement(name, major, minor));
        self
    }

    /// A capability the add-in can use when the host has it.
    pub fn optional(mut self, name: &str, major: u32, minor: u32) -> Self {
        self.optional.push(requirement(name, major, minor));
        self
    }

    /// Adds a command (`addin-commands@0`). `P` is the parameter type, `R` the result.
    pub fn command<P, R>(mut self, command: Command, mut handler: impl FnMut(&mut S, &Context, P) -> Result<R, Failure> + Send + 'static) -> Self
    where
        P: DeserializeOwned,
        R: Serialize,
    {
        let what = format!("command {}", command.0.name);
        let run: Handler<S> = Box::new(move |s, cx, params| handler(s, cx, parse(params, &what)?).and_then(encode));
        self.commands.push((command.0, run));
        self
    }

    /// Serves a request of the add-in's own capability (`goals.plan`, ...) by method name.
    pub fn request<P, R>(mut self, method: &str, mut handler: impl FnMut(&mut S, &Context, P) -> Result<R, Failure> + Send + 'static) -> Self
    where
        P: DeserializeOwned,
        R: Serialize,
    {
        let what = method.to_owned();
        let run: Handler<S> = Box::new(move |s, cx, params| handler(s, cx, parse(params, &what)?).and_then(encode));
        self.requests.push((method.to_owned(), run));
        self
    }

    /// Hears a notification of the host (`design.bodies`, `design.selection`, `workspace.enter`...).
    /// Served in order with requests, after `core.ready`.
    pub fn on_notify(mut self, method: &str, handler: impl FnMut(&mut S, &Context, Value) + Send + 'static) -> Self {
        self.notifies.push((method.to_owned(), Box::new(handler)));
        self
    }

    /// A docked panel (`ui@0`). `describe` builds its tree from the state with [`crate::node`].
    /// `role` is `tool_panel` for a docked tool panel.
    pub fn panel(mut self, id: &str, title: &str, role: &str, describe: impl Fn(&S) -> Value + Send + 'static) -> Self {
        self.panels
            .push(Panel { decl: ModuleDecl { id: id.to_owned(), title: title.to_owned(), role: role.to_owned() }, describe: Box::new(describe) });
        self
    }

    /// Hears the user's input on any panel: `(state, cx, module, node, act, phase)`. The panel is
    /// redrawn from the state afterwards.
    pub fn on_intent(mut self, handler: impl FnMut(&mut S, &Context, &str, &str, &Value, &str) -> Result<(), Failure> + Send + 'static) -> Self {
        self.intent = Some(Box::new(handler));
        self
    }

    /// A workspace (ribbon tabs and docked panels) listed beside the host's own. Its ribbon
    /// buttons name commands added with [`App::command`]; its panels name panels added with
    /// [`App::panel`]. Repeat it in `addin.json`'s `workspaces`.
    pub fn workspace(mut self, workspace: Workspace) -> Self {
        self.workspaces.push(workspace);
        self
    }

    /// Called once with the capabilities the host granted.
    pub fn on_ready(mut self, handler: impl FnMut(&mut S, &Ready) + Send + 'static) -> Self {
        self.ready = Some(Box::new(handler));
        self
    }

    /// Serves the add-in until the host shuts it down; see [`crate::serve`].
    #[cfg(not(target_arch = "wasm32"))]
    pub fn serve(self) -> std::io::Result<()> {
        crate::serve(self)
    }
}

impl<S: Send + 'static> Addin for App<S> {
    fn product(&self) -> Product {
        self.product.clone()
    }

    fn requires(&self) -> Vec<Requirement> {
        use craft_channel::{commands, ui, workspace};
        let mut r = Vec::new();
        if !self.panels.is_empty() {
            r.push(requirement(ui::NAME, ui::MAJOR, ui::MINOR));
        }
        if !self.commands.is_empty() {
            r.push(requirement(commands::NAME, commands::MAJOR, commands::MINOR));
        }
        if !self.workspaces.is_empty() {
            r.push(requirement(workspace::NAME, workspace::MAJOR, workspace::MINOR));
        }
        r.extend(self.requires.iter().cloned());
        r
    }

    fn optional(&self) -> Vec<Requirement> {
        self.optional.clone()
    }

    fn workspaces(&self) -> Vec<Workspace> {
        self.workspaces.clone()
    }

    fn ready(&mut self, ready: &Ready) {
        if self.state.is_none()
            && let Some(init) = self.init.take()
        {
            self.state = Some(init());
        }
        if let (Some(h), Some(state)) = (&mut self.ready, &mut self.state) {
            h(state, ready);
        }
    }

    fn commands(&self) -> Vec<CommandSpec> {
        self.commands.iter().map(|(spec, _)| spec.clone()).collect()
    }

    fn run_command(&mut self, cx: &Context, name: &str, params: Value) -> Result<Value, Failure> {
        let Some(state) = self.state.as_mut() else { return Err(no_state()) };
        match self.commands.iter_mut().find(|(spec, _)| spec.name == name) {
            Some((_, handler)) => handler(state, cx, params),
            None => Err(core::Code::BadParams.failure("The add-in has no such command.").with_detail(name.to_owned())),
        }
    }

    fn modules(&self) -> Vec<ModuleDecl> {
        self.panels.iter().map(|p| p.decl.clone()).collect()
    }

    fn describe(&self, module: &str) -> Option<Value> {
        let state = self.state.as_ref()?;
        self.panels.iter().find(|p| p.decl.id == module).map(|p| (p.describe)(state))
    }

    fn intent(&mut self, cx: &Context, module: &str, node: &str, act: &Value, phase: &str) -> Result<(), Failure> {
        let Some(state) = self.state.as_mut() else { return Err(no_state()) };
        match &mut self.intent {
            Some(h) => h(state, cx, module, node, act, phase),
            None => Ok(()),
        }
    }

    fn request(&mut self, cx: &Context, method: &str, params: Value) -> Option<Result<Value, Failure>> {
        let state = self.state.as_mut()?;
        let (_, handler) = self.requests.iter_mut().find(|(m, _)| m == method)?;
        Some(handler(state, cx, params))
    }

    fn notify(&mut self, cx: &Context, method: &str, params: Value) {
        let Some(state) = self.state.as_mut() else { return };
        for (m, handler) in &mut self.notifies {
            if m == method {
                handler(state, cx, params.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn the_state_is_built_at_core_ready_and_not_before() {
        let built = Arc::new(AtomicBool::new(false));
        let flag = built.clone();
        let mut app = App::new("t", "T", "1", move || {
            flag.store(true, Ordering::SeqCst);
            7u32
        })
        .panel("t.p", "P", "tool_panel", |n: &u32| json!({ "n": n }));
        assert!(!built.load(Ordering::SeqCst), "building the App must not build the state");
        assert!(app.describe("t.p").is_none(), "nothing is described before core.ready");
        app.ready(&Ready { capabilities: vec![], absent: vec![], auth: None });
        assert!(built.load(Ordering::SeqCst));
        assert_eq!(app.describe("t.p"), Some(json!({ "n": 7 })));
    }
}
