//! results-overlay: computes a scalar field on a body the host sends and shows it two ways.
//! DRAFT: protocol major 0.
//!
//! The host sends `design.bodies` (display meshes, mm) whenever the design changes. The command
//! `height-field` computes the height (z) of every mesh position and of every triangle's centre and
//! sends:
//!
//! - `values.show`: one number per mesh position; the host colours the body on its analysis ramp and
//!   draws the legend (`design@0` + `values@0`).
//! - `overlay.show`: an arrow on a sample of the triangles along the surface normal, coloured by the
//!   same field with its own legend (`overlay@0`).
//!
//! Results are bound to the body's `revision`: the host drops values for a mesh that has moved on.

use craft_addin::craft_channel::design::{Bodies, Body};
use craft_addin::craft_channel::overlay::{FieldInfo, GlyphSet, Legend, PointField, Set, Shape};
use craft_addin::{App, Command, Context, Failure, Value, json, node, refuse};
use serde::{Deserialize, Serialize};

const PANEL: &str = "results.panel";
/// At most this many arrows (the host accepts 100,000; a few thousand read well).
const MAX_ARROWS: usize = 3000;

#[derive(Default)]
struct State {
    bodies: Vec<Body>,
    /// "low high" of the last result, for the panel.
    range: Option<(f64, f64)>,
    status: String,
}

#[derive(Deserialize, Default)]
struct HeightField {
    /// The body to colour; the first one when absent.
    body: Option<String>,
}

#[derive(Serialize)]
struct Summary {
    body: String,
    revision: u64,
    low: f64,
    high: f64,
    positions: usize,
    arrows: usize,
}

/// The field on one body: the height of every position, and the arrows.
pub struct Field {
    pub low: f64,
    pub high: f64,
    pub per_position: Vec<f64>,
    pub glyphs: GlyphSet,
}

/// Height (z, mm) of each mesh position, and an arrow per sampled triangle along its normal,
/// carrying the height of the triangle's centre.
pub fn compute(body: &Body) -> Field {
    let z = |i: usize| body.positions.get(i * 3 + 2).copied().unwrap_or(0.0);
    let per_position: Vec<f64> = (0..body.position_count()).map(z).collect();
    let low = per_position.iter().copied().fold(f64::INFINITY, f64::min);
    let high = per_position.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let (low, high) = if low.is_finite() && high.is_finite() { (low, high) } else { (0.0, 0.0) };
    let tris = body.triangles.len() / 3;
    let stride = tris.div_ceil(MAX_ARROWS).max(1);
    let (mut positions, mut directions, mut heights) = (Vec::new(), Vec::new(), Vec::new());
    for t in (0..tris).step_by(stride) {
        let corner = |k: usize| {
            let i = body.triangles.get(t * 3 + k).copied().unwrap_or(0) as usize;
            let at = |c: usize| body.positions.get(i * 3 + c).copied().unwrap_or(0.0);
            [at(0), at(1), at(2)]
        };
        let (a, b, c) = (corner(0), corner(1), corner(2));
        let centre = [(a[0] + b[0] + c[0]) / 3.0, (a[1] + b[1] + c[1]) / 3.0, (a[2] + b[2] + c[2]) / 3.0];
        let (u, v) = ([b[0] - a[0], b[1] - a[1], b[2] - a[2]], [c[0] - a[0], c[1] - a[1], c[2] - a[2]]);
        let n = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        if len > 0.0 {
            positions.extend(centre);
            directions.extend(n.map(|x| x / len));
            heights.push(Some(centre[2]));
        }
    }
    let glyphs =
        GlyphSet { shape: Shape::Arrow, positions, directions, scale: None, fields: vec![PointField { name: "height".into(), values: heights }] };
    Field { low, high, per_position, glyphs }
}

fn height_field(state: &mut State, cx: &Context, p: HeightField) -> Result<Summary, Failure> {
    let body = match &p.body {
        Some(name) => state.bodies.iter().find(|b| &b.name == name),
        None => state.bodies.first(),
    }
    .ok_or_else(|| refuse("results.no_body", "Open a design with a closed body first.", "body"))?;
    let field = compute(body);
    let arrows = field.glyphs.positions.len() / 3;
    cx.notify(
        "values.show",
        &json!({
            "body": body.name, "revision": body.revision, "title": "Height", "unit": "mm",
            "low": field.low, "high": field.high, "values": field.per_position,
        }),
    );
    let set = Set {
        id: "height-arrows".into(),
        body: body.name.clone(),
        revision: body.revision,
        title: "Height".into(),
        fields: vec![FieldInfo { name: "height".into(), title: "Height".into(), unit: "mm".into(), low: field.low, high: field.high }],
        color_by: "height".into(),
        legend: Legend::Own,
        lines: vec![],
        glyphs: vec![field.glyphs],
    };
    cx.show_overlay(&set)
        .map_err(|e| craft_addin::craft_channel::message::core::Code::Internal.failure("The overlay broke its bounds.").with_detail(e))?;
    state.range = Some((field.low, field.high));
    state.status = format!("{} on {}", "Height field shown", body.name);
    Ok(Summary { body: body.name.clone(), revision: body.revision, low: field.low, high: field.high, positions: body.position_count(), arrows })
}

fn clear(state: &mut State, cx: &Context, _: Value) -> Result<Value, Failure> {
    cx.notify("values.clear", &json!({}));
    cx.clear_overlay(None);
    state.range = None;
    state.status = "Cleared.".into();
    Ok(json!({}))
}

fn tree(state: &State) -> Value {
    let range = state.range.map_or("-".to_owned(), |(l, h)| format!("{l:.2} to {h:.2} mm"));
    let none = state.bodies.is_empty().then_some("No body from the design yet.");
    node::section(
        PANEL,
        Some("Height field"),
        vec![
            node::readout(&format!("{PANEL}/bodies"), "Bodies", &state.bodies.len().to_string()),
            node::action(&format!("{PANEL}/compute"), "Show height", "results.height-field", none),
            node::action(&format!("{PANEL}/clear"), "Clear", "results.clear", None),
            node::readout(&format!("{PANEL}/range"), "Range", &range),
            node::readout(&format!("{PANEL}/status"), "Status", if state.status.is_empty() { "Idle" } else { &state.status }),
        ],
    )
}

fn main() -> std::process::ExitCode {
    let app = App::new("results", "Results overlay", env!("CARGO_PKG_VERSION"), State::default)
        .requires("design", 0, 2)
        .requires("values", 0, 1)
        .requires("overlay", 0, 0)
        .command(
            Command::new("height-field", "Show height", "Colours the body by height (z) and draws arrows along the surface normals.")
                .params_schema(json!({"type": "object", "properties": {"body": {"type": "string"}}})),
            height_field,
        )
        .command(Command::new("clear", "Clear", "Removes the colours and the overlay."), clear)
        .panel(PANEL, "Results", "tool_panel", tree)
        .on_intent(|state: &mut State, cx, _module, node_id, act, _phase| {
            if node::is_activate(act) {
                match node_id.strip_prefix(PANEL).unwrap_or_default() {
                    "/compute" => {
                        height_field(state, cx, HeightField::default())?;
                    }
                    "/clear" => {
                        clear(state, cx, json!({}))?;
                    }
                    _ => {}
                }
            }
            Ok(())
        })
        .on_notify("design.bodies", |state: &mut State, cx, params| {
            match serde_json::from_value::<Bodies>(params) {
                // A mesh that fails its own bounds check is dropped, never half used.
                Ok(b) => state.bodies = b.bodies.into_iter().filter(|body| body.check().is_ok()).collect(),
                Err(e) => cx.log(craft_addin::craft_channel::message::core::Level::Warn, &format!("design.bodies not understood: {e}")),
            }
            // The meshes moved on: what was shown no longer matches them.
            state.range = None;
            cx.snapshot(PANEL, tree(state));
        });
    match app.serve() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("results-overlay: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use craft_addin::craft_channel::design::Face;

    fn cube() -> Body {
        let p =
            vec![0.0, 0.0, 0.0, 10.0, 0.0, 0.0, 10.0, 10.0, 0.0, 0.0, 10.0, 0.0, 0.0, 0.0, 10.0, 10.0, 0.0, 10.0, 10.0, 10.0, 10.0, 0.0, 10.0, 10.0];
        let triangles: Vec<u32> = vec![0, 2, 1, 0, 3, 2, 4, 5, 6, 4, 6, 7, 0, 1, 5, 0, 5, 4, 2, 3, 7, 2, 7, 6, 1, 2, 6, 1, 6, 5, 3, 0, 4, 3, 4, 7];
        Body {
            name: "Box".into(),
            revision: 3,
            positions: p,
            normals: vec![0.0; 24],
            triangles,
            tri_face: (0..12).map(|t| t / 2).collect(),
            faces: (0..6).map(|i| Face { name: format!("f{i}"), plane_normal: None }).collect(),
        }
    }

    #[test]
    fn height_is_z_and_the_overlay_is_within_bounds() {
        let body = cube();
        body.check().unwrap();
        let f = compute(&body);
        assert_eq!((f.low, f.high), (0.0, 10.0));
        assert_eq!(f.per_position.len(), 8);
        assert_eq!(f.glyphs.positions.len(), 12 * 3);
        // Outward normals: the top face's arrows point up.
        assert!(f.glyphs.directions.chunks(3).any(|d| d[2] > 0.99));
        let set = Set {
            id: "s".into(),
            body: body.name,
            revision: 3,
            title: "Height".into(),
            fields: vec![FieldInfo { name: "height".into(), title: "Height".into(), unit: "mm".into(), low: f.low, high: f.high }],
            color_by: "height".into(),
            legend: Legend::Own,
            lines: vec![],
            glyphs: vec![f.glyphs],
        };
        set.check().unwrap();
    }
}
