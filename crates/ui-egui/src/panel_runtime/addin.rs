//! Docked panels of a Craft add-in's workspace (feature `addins`). The add-in's ui-intent trees
//! are described each frame by `crate::addins`; this controller only places and draws them.
use std::sync::Arc;

use sha2::{Digest, Sha256};
use solidcraft_engine::panels::*;

use super::*;
use crate::addins::bridge::Bridge;

/// The panel kind one add-in module has in every layout.
pub(crate) fn kind_for(module: &str) -> PanelResult<PanelKind> {
    let mut hash = Sha256::new();
    hash.update(b"craft-addin\0");
    hash.update(module.as_bytes());
    let hex: String = hash.finalize().iter().take(20).map(|b| format!("{b:02x}")).collect();
    PanelKind::new(format!("addin.{hex}"))
}

pub(crate) fn registration(module: &str, zone: Zone) -> PanelResult<PanelSpec> {
    let min_height = solidcraft_theme::Tokens::get().control_height;
    Ok(PanelSpec {
        kind: kind_for(module)?,
        title_key: "ui.plugin_panel_badge".into(),
        icon: crate::plugin_images::GENERIC.into(),
        allowed_zones: [Zone::Left, Zone::Right, Zone::Bottom, Zone::Floating].into_iter().collect(),
        default_zone: zone,
        min_size: Size { width: 240.0, height: min_height },
        default_size: Size { width: crate::prefs::DEFAULT_BROWSER_WIDTH + 40.0, height: 420.0 },
        max_size: Size { width: MAX_LOGICAL, height: MAX_LOGICAL },
        edge_rule: EdgeRule::None,
        surface: PanelSurface::Translucent,
        features: PanelFeatures { popout: false, ..Default::default() },
        side_height_policy: SideHeightPolicy::Content,
        fixed_bottom_height: None,
        bottom_always_open: false,
        header_actions: Vec::new(),
        text_heavy: true,
    })
}

pub(crate) fn binding(module: &str, bridge: &Bridge) -> ControllerBinding {
    let module = module.to_owned();
    let bridge = bridge.clone();
    ControllerBinding {
        ownership: Ownership::Application,
        create: Box::new(move |_, _| Ok(Box::new(AddinController { module: module.clone(), bridge: bridge.clone() }))),
    }
}

struct AddinController {
    module: String,
    bridge: Bridge,
}

impl PanelController for AddinController {
    fn availability(&self, _owner: &ContentOwner, _models: &dyn PanelModels) -> Availability {
        Availability::Available
    }
    fn update(&mut self, _owner: &ContentOwner, _services: &mut ContentServices<'_>) -> PanelResult<()> {
        Ok(())
    }
    fn presentation(&self) -> PanelPresentation {
        let title = self.bridge.title(&self.module);
        PanelPresentation {
            title,
            icon: crate::plugin_images::GENERIC.into(),
            status: None,
            attention: false,
            actions: Vec::new(),
            menu_heading: None,
        }
    }
    fn prepare_lifecycle(&self, _event: &LifecycleEvent) -> PanelResult<()> {
        Ok(())
    }
    fn lifecycle(&mut self, _event: &LifecycleEvent) {}
    fn render(&mut self, slot: ContentSlot, ui: &mut egui::Ui, context: &PanelContext, _services: &mut ContentServices<'_>) -> PanelResult<()> {
        if !matches!(slot, ContentSlot::Body | ContentSlot::Inline) {
            return Ok(());
        }
        let presented: Option<Arc<_>> = ui.push_id(("craft-addin-panel", &self.module), |ui| self.bridge.draw(ui, &self.module)).inner;
        if !context.preview_geometry
            && let Some(described) = presented
        {
            self.bridge.presented(described);
        }
        Ok(())
    }
    fn action(&mut self, _owner: &ContentOwner, _action: &ControlId, _services: &mut ContentServices<'_>) -> PanelResult<()> {
        Err(error(Rule::Capability, "add-in panel has no header actions"))
    }
}
