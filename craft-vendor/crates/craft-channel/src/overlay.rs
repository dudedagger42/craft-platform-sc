//! `overlay@0` (draft): result geometry the host draws over a body, coloured by a named field.
//!
//! | method | kind | direction |
//! |---|---|---|
//! | `overlay.show` | notify | add-in -> host: a [`Set`] of polylines and glyphs (replaces the set with the same id) |
//! | `overlay.clear` | notify | add-in -> host: one set by id, or every set of the add-in |
//!
//! Lengths are millimetres; points and directions are flat x, y, z triples. A set is bound to the
//! [`crate::design::Body::revision`] it was computed for, so the host shows nothing on a body that
//! has moved on. Every bound below is checked by [`Set::check`]; a receiver refuses a set that
//! fails it rather than drawing part of it.

use serde::{Deserialize, Serialize};

pub const OVERLAY: &str = "overlay";
pub const MAJOR: u32 = 0;
pub const MINOR: u32 = 0;

pub const SHOW: &str = "overlay.show";
pub const CLEAR: &str = "overlay.clear";

/// Most polylines in one set (the FieldCraft streamline cap).
pub const MAX_POLYLINES: usize = 2000;
/// Most points over all polylines of one set.
pub const MAX_POINTS: usize = 2_000_000;
/// Most glyphs in one glyph set.
pub const MAX_GLYPHS: usize = 100_000;
/// Most glyph sets in one set.
pub const MAX_GLYPH_SETS: usize = 16;
/// Most fields a set declares, and most a polyline or glyph set carries.
pub const MAX_FIELDS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Legend {
    /// A legend for this set alone.
    Own,
    /// The one legend of every set that asks for it (same field name and unit).
    Shared,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    Arrow,
    Cone,
}

/// What a field is called and the ends of its colour ramp.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldInfo {
    pub name: String,
    pub title: String,
    pub unit: String,
    pub low: f64,
    pub high: f64,
}

/// One value per point (or glyph); `null` where there is none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PointField {
    pub name: String,
    pub values: Vec<Option<f64>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Polyline {
    /// x, y, z per point, at least two points.
    pub points: Vec<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<PointField>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GlyphSet {
    pub shape: Shape,
    /// x, y, z per glyph.
    pub positions: Vec<f64>,
    /// x, y, z per glyph; the length is the magnitude.
    pub directions: Vec<f64>,
    /// Millimetres per unit of direction length; absent lets the host choose one for the set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<PointField>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Set {
    /// Showing a set with an id already shown replaces it.
    pub id: String,
    pub body: String,
    /// The `design.bodies` revision the geometry was computed for.
    pub revision: u64,
    /// What the set is, for the legend.
    pub title: String,
    pub fields: Vec<FieldInfo>,
    /// The name of the field that colours the set.
    pub color_by: String,
    pub legend: Legend,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<Polyline>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub glyphs: Vec<GlyphSet>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Clear {
    /// The set to remove; absent removes every set of the add-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

fn triples(what: &str, v: &[f64]) -> Result<usize, String> {
    if !v.len().is_multiple_of(3) {
        return Err(format!("{what}: {} numbers are not x, y, z triples", v.len()));
    }
    if v.iter().any(|c| !c.is_finite()) {
        return Err(format!("{what}: a coordinate is not a finite number"));
    }
    Ok(v.len() / 3)
}

fn point_fields(what: &str, fields: &[PointField], count: usize, declared: &[FieldInfo]) -> Result<(), String> {
    if fields.len() > MAX_FIELDS {
        return Err(format!("{what}: {} fields (at most {MAX_FIELDS})", fields.len()));
    }
    for (i, f) in fields.iter().enumerate() {
        if !declared.iter().any(|d| d.name == f.name) {
            return Err(format!("{what}: field `{}` is not declared by the set", f.name));
        }
        if fields.iter().take(i).any(|g| g.name == f.name) {
            return Err(format!("{what}: field `{}` appears twice", f.name));
        }
        if f.values.len() != count {
            return Err(format!("{what}: field `{}` has {} values for {count} points", f.name, f.values.len()));
        }
        if f.values.iter().flatten().any(|v| !v.is_finite()) {
            return Err(format!("{what}: field `{}` has a value that is not a finite number", f.name));
        }
    }
    Ok(())
}

impl Set {
    /// Everything a receiver checks before drawing: bounds, lengths, finite numbers, and that
    /// every field a line or glyph carries is one the set declared (`color_by` included).
    pub fn check(&self) -> Result<(), String> {
        if self.id.is_empty() {
            return Err("overlay set: empty id".into());
        }
        let id = &self.id;
        if self.fields.len() > MAX_FIELDS {
            return Err(format!("overlay `{id}`: {} fields (at most {MAX_FIELDS})", self.fields.len()));
        }
        for (i, f) in self.fields.iter().enumerate() {
            if f.name.is_empty() || self.fields.iter().take(i).any(|g| g.name == f.name) {
                return Err(format!("overlay `{id}`: field names must be non-empty and distinct"));
            }
            if !f.low.is_finite() || !f.high.is_finite() || f.low > f.high {
                return Err(format!("overlay `{id}`: field `{}` needs finite low <= high", f.name));
            }
        }
        if !self.fields.iter().any(|f| f.name == self.color_by) {
            return Err(format!("overlay `{id}`: color_by `{}` is not a declared field", self.color_by));
        }
        if self.lines.len() > MAX_POLYLINES {
            return Err(format!("overlay `{id}`: {} polylines (at most {MAX_POLYLINES})", self.lines.len()));
        }
        let mut total = 0usize;
        for (i, line) in self.lines.iter().enumerate() {
            let what = format!("overlay `{id}` line {i}");
            let n = triples(&what, &line.points)?;
            if n < 2 {
                return Err(format!("{what}: {n} points (at least 2)"));
            }
            total = total.saturating_add(n);
            if total > MAX_POINTS {
                return Err(format!("overlay `{id}`: more than {MAX_POINTS} points"));
            }
            point_fields(&what, &line.fields, n, &self.fields)?;
            if !line.fields.iter().any(|f| f.name == self.color_by) {
                return Err(format!("{what}: it carries no `{}` values", self.color_by));
            }
        }
        if self.glyphs.len() > MAX_GLYPH_SETS {
            return Err(format!("overlay `{id}`: {} glyph sets (at most {MAX_GLYPH_SETS})", self.glyphs.len()));
        }
        for (i, g) in self.glyphs.iter().enumerate() {
            let what = format!("overlay `{id}` glyphs {i}");
            let n = triples(&what, &g.positions)?;
            if triples(&what, &g.directions)? != n {
                return Err(format!("{what}: positions and directions differ in length"));
            }
            if n > MAX_GLYPHS {
                return Err(format!("{what}: {n} glyphs (at most {MAX_GLYPHS})"));
            }
            if g.scale.is_some_and(|s| !s.is_finite() || s <= 0.0) {
                return Err(format!("{what}: scale must be a positive finite number"));
            }
            point_fields(&what, &g.fields, n, &self.fields)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn speed() -> FieldInfo {
        FieldInfo { name: "speed".into(), title: "Speed".into(), unit: "m/s".into(), low: 0.0, high: 10.0 }
    }

    fn field(n: usize) -> PointField {
        PointField { name: "speed".into(), values: (0..n).map(|i| Some(i as f64)).collect() }
    }

    fn set() -> Set {
        Set {
            id: "streamlines".into(),
            body: "Pod".into(),
            revision: 4,
            title: "Streamlines".into(),
            fields: vec![speed()],
            color_by: "speed".into(),
            legend: Legend::Shared,
            lines: vec![Polyline { points: vec![0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 2.0, 0.0, 0.0], fields: vec![field(3)] }],
            glyphs: vec![GlyphSet { shape: Shape::Arrow, positions: vec![0.0; 6], directions: vec![1.0; 6], scale: None, fields: vec![field(2)] }],
        }
    }

    fn refused(s: &Set, what: &str) {
        let e = s.check().unwrap_err();
        assert!(e.contains(what), "{e} should mention {what}");
    }

    #[test]
    fn a_good_set_passes_and_round_trips() {
        let s = set();
        assert_eq!(s.check(), Ok(()));
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains(r#""legend":"shared""#) && !json.contains("scale"));
        assert_eq!(serde_json::from_str::<Set>(&json).unwrap(), s);
        let gaps = r#"{"name":"speed","values":[1,null,2.5]}"#;
        assert_eq!(serde_json::from_str::<PointField>(gaps).unwrap().values, vec![Some(1.0), None, Some(2.5)]);
        assert_eq!(serde_json::to_string(&Clear::default()).unwrap(), "{}");
    }

    #[test]
    fn hostile_sets_are_refused() {
        let mut s = set();
        s.lines[0].points.pop();
        refused(&s, "triples");
        let mut s = set();
        s.lines[0].points.truncate(3);
        s.lines[0].fields[0].values.truncate(1);
        refused(&s, "at least 2");
        let mut s = set();
        s.lines[0].points[4] = f64::INFINITY;
        refused(&s, "finite");
        let mut s = set();
        s.lines[0].fields[0].values.pop();
        refused(&s, "values for 3 points");
        let mut s = set();
        s.lines[0].fields[0].values[1] = Some(f64::NAN);
        refused(&s, "finite");
        let mut s = set();
        s.lines[0].fields[0].name = "pressure".into();
        refused(&s, "not declared");
        let mut s = set();
        s.lines[0].fields.clear();
        refused(&s, "carries no");
        let mut s = set();
        s.color_by = "pressure".into();
        refused(&s, "color_by");
        let mut s = set();
        s.fields[0].low = 11.0;
        refused(&s, "low <= high");
        let mut s = set();
        s.fields.push(speed());
        refused(&s, "distinct");
        let mut s = set();
        s.id.clear();
        refused(&s, "empty id");
        let mut s = set();
        s.glyphs[0].directions.truncate(3);
        refused(&s, "differ");
        let mut s = set();
        s.glyphs[0].scale = Some(0.0);
        refused(&s, "scale");
        let mut s = set();
        s.glyphs[0].fields[0].values.pop();
        refused(&s, "values for 2 points");
    }

    #[test]
    fn the_caps_hold() {
        let mut s = set();
        s.lines = vec![s.lines[0].clone(); MAX_POLYLINES + 1];
        refused(&s, "polylines");
        let mut s = set();
        let long = Polyline { points: vec![0.0; 3 * (MAX_POINTS / 2 + 1)], fields: vec![field(MAX_POINTS / 2 + 1)] };
        s.lines = vec![long.clone(), long];
        refused(&s, "points");
        let mut s = set();
        s.glyphs = vec![s.glyphs[0].clone(); MAX_GLYPH_SETS + 1];
        refused(&s, "glyph sets");
        let mut s = set();
        let n = MAX_GLYPHS + 1;
        s.glyphs = vec![GlyphSet { shape: Shape::Cone, positions: vec![0.0; 3 * n], directions: vec![0.0; 3 * n], scale: Some(1.0), fields: vec![] }];
        refused(&s, "glyphs (at most");
        let mut s = set();
        s.fields = (0..=MAX_FIELDS).map(|i| FieldInfo { name: format!("f{i}"), ..speed() }).collect();
        s.color_by = "f0".into();
        refused(&s, "fields (at most");
    }

    #[test]
    fn json_the_schema_forbids_does_not_parse() {
        let base = |extra: &str| format!(r#"{{"id":"s","body":"B","revision":1,"title":"S","fields":[],"color_by":"x","legend":"own"{extra}}}"#);
        assert!(serde_json::from_str::<Set>(&base("")).is_ok());
        assert!(serde_json::from_str::<Set>(&base("").replace("own", "both")).is_err());
        assert!(serde_json::from_str::<Set>(&base("").replace(r#""revision":1"#, r#""revision":-1"#)).is_err());
        assert!(serde_json::from_str::<Set>(&base(r#","lines":[{"points":[0,0,0,1,"x",0]}]"#)).is_err());
        assert!(serde_json::from_str::<Set>(&base(r#","lines":[{"points":[0,0,0,1,1e309,0]}]"#)).is_err());
        assert!(serde_json::from_str::<Set>(&base(r#","glyphs":[{"shape":"sphere","positions":[],"directions":[]}]"#)).is_err());
        assert!(serde_json::from_str::<Set>(&base(r#","glyphs":[{"shape":"arrow","positions":[],"directions":[],"scale":"auto"}]"#)).is_err());
    }

    #[test]
    fn the_valid_fixtures_parse_into_the_types() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../capabilities/overlay/0/valid");
        let mut shown = 0;
        for entry in std::fs::read_dir(dir).unwrap() {
            let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
            let v: serde_json::Value = serde_json::from_str(&text).unwrap();
            match v["method"].as_str() {
                Some(SHOW) => {
                    serde_json::from_value::<Set>(v["params"].clone()).unwrap().check().unwrap();
                    shown += 1;
                }
                Some(CLEAR) => drop(serde_json::from_value::<Clear>(v.get("params").cloned().unwrap_or_else(|| serde_json::json!({}))).unwrap()),
                other => panic!("unexpected method {other:?}"),
            }
        }
        assert_eq!(shown, 2);
    }
}
