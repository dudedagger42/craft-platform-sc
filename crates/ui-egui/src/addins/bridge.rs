//! What the docked add-in panels draw, shared between [`super`] (which describes the modules
//! each frame) and the panel runtime's controllers (which only draw).
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use crate::ui_intent::{Described, IntentSink};

#[derive(Default)]
pub(crate) struct View {
    pub described: Option<Arc<Described>>,
    pub presentation: crate::ui_kit::PresentationState,
    pub title: String,
    /// Shown instead of the tree while the add-in starts, or above it when it stopped.
    pub note: Option<String>,
    /// The note offers Restart (the add-in stopped or could not start).
    pub restart: bool,
    /// The note offers "Trust this build" (a developer add-in changed since it was allowed).
    pub trust: bool,
}

#[derive(Default)]
pub(crate) struct Inner {
    pub views: BTreeMap<String, View>,
    pub presented: Vec<Arc<Described>>,
    pub sink: Option<IntentSink>,
    /// The first time a panel drew after the workspace was chosen.
    pub first_draw: Option<Instant>,
    pub restart: bool,
    pub trust: bool,
}

#[derive(Clone, Default)]
pub(crate) struct Bridge(pub Rc<RefCell<Inner>>);

impl Bridge {
    pub(crate) fn title(&self, module: &str) -> String {
        self.0
            .try_borrow()
            .ok()
            .and_then(|b| b.views.get(module).map(|v| v.title.clone()))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| module.to_owned())
    }

    pub(crate) fn draw(&self, ui: &mut egui::Ui, module: &str) -> Option<Arc<Described>> {
        let Ok(mut inner) = self.0.try_borrow_mut() else { return None };
        if inner.first_draw.is_none() {
            inner.first_draw = Some(Instant::now());
        }
        let sink = inner.sink.clone();
        let view = inner.views.entry(module.to_owned()).or_default();
        let mut restart = false;
        let mut trust = false;
        if let Some(note) = &view.note {
            ui.add_space(4.0);
            ui.label(note);
            if view.restart {
                restart = crate::ui_kit::button(ui, tr!("addins.restart"), crate::ui_kit::Button::Normal).clicked();
            }
            if view.trust {
                trust = crate::ui_kit::button(ui, tr!("addins.trust_build"), crate::ui_kit::Button::Normal).clicked();
            }
            ui.add_space(4.0);
        }
        let shown = match (&view.described, &sink) {
            (Some(described), Some(sink)) => {
                let described = described.clone();
                crate::ui_kit::present::present(ui, &described, &mut view.presentation, sink);
                Some(described)
            }
            _ => None,
        };
        if restart {
            inner.restart = true;
        }
        if trust {
            inner.trust = true;
        }
        shown
    }

    pub(crate) fn presented(&self, described: Arc<Described>) {
        if let Ok(mut inner) = self.0.try_borrow_mut() {
            inner.presented.push(described);
        }
    }
}
