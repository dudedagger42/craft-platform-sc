//! `design@0` and `values@0` (drafts): the host's bodies and selection going to an add-in, and a
//! value per mesh position coming back to colour a body with.
//!
//! | method | kind | direction |
//! |---|---|---|
//! | `design.bodies` | notify | host -> add-in: the closed bodies' display meshes, whenever they change |
//! | `design.selection` | notify | host -> add-in: the faces selected, whenever that changes |
//! | `values.show` | notify | add-in -> host: colour `body` by one value per position of mesh `revision` |
//! | `values.clear` | notify | add-in -> host |
//!
//! Lengths are millimetres. A body's `revision` names one mesh: values for an older revision are
//! dropped by the host, so a result never lands on geometry it was not computed for. Meshes travel
//! as JSON arrays in this draft; the buffer frames are the planned carrier.

use serde::{Deserialize, Serialize};

pub const DESIGN: &str = "design";
pub const VALUES: &str = "values";
pub const MAJOR: u32 = 0;
/// The minor of `design@0`.
pub const MINOR: u32 = 2;
/// The minor of `values@0` (its schema says the same: `capabilities/values/0.json`). It is not `MINOR`:
/// `design` and `values` are separate capabilities with their own versions.
pub const VALUES_MINOR: u32 = 1;

pub const BODIES: &str = "design.bodies";
pub const SELECTION: &str = "design.selection";
pub const SHOW: &str = "values.show";
pub const CLEAR: &str = "values.clear";

/// Most triangles of one body the host sends.
pub const MAX_TRIANGLES: usize = 400_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Face {
    /// The face's persistent name in the design.
    pub name: String,
    /// The outward unit normal of a plane face.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plane_normal: Option<[f64; 3]>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Body {
    pub name: String,
    pub revision: u64,
    /// x, y, z per position.
    pub positions: Vec<f64>,
    /// x, y, z per position, unit length.
    pub normals: Vec<f32>,
    /// Three position indices per triangle, counter-clockwise from outside.
    pub triangles: Vec<u32>,
    /// The face index of every triangle.
    pub tri_face: Vec<u32>,
    pub faces: Vec<Face>,
}

impl Body {
    pub fn position_count(&self) -> usize {
        self.positions.len() / 3
    }

    /// Lengths agree and every index is in range: what a receiver checks before using a body.
    pub fn check(&self) -> Result<(), String> {
        let n = self.position_count();
        let t = self.triangles.len() / 3;
        if !self.positions.len().is_multiple_of(3) || self.normals.len() != self.positions.len() || !self.triangles.len().is_multiple_of(3) {
            return Err(format!("body `{}`: array lengths do not agree", self.name));
        }
        if t > MAX_TRIANGLES || self.tri_face.len() != t {
            return Err(format!("body `{}`: {t} triangles, {} face tags (at most {MAX_TRIANGLES})", self.name, self.tri_face.len()));
        }
        if self.triangles.iter().any(|&i| i as usize >= n) || self.tri_face.iter().any(|&f| f as usize >= self.faces.len()) {
            return Err(format!("body `{}`: an index is out of range", self.name));
        }
        if self.positions.iter().any(|c| !c.is_finite()) {
            return Err(format!("body `{}`: a position is not a finite number", self.name));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Bodies {
    /// The design's file, when it has been saved (for a hand-off to the standalone app).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub bodies: Vec<Body>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FacePick {
    pub body: String,
    pub face: u32,
}

/// A point picked on a body's surface (design 0.2): where a streamline can start.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PointPick {
    pub body: String,
    /// The face the point is on, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub face: Option<u32>,
    /// Millimetres.
    pub position: [f64; 3],
    /// The outward unit normal of the surface there.
    pub normal: [f64; 3],
}

impl PointPick {
    pub fn check(&self) -> Result<(), String> {
        if self.position.iter().chain(&self.normal).any(|c| !c.is_finite()) {
            return Err(format!("point on `{}`: a coordinate is not a finite number", self.body));
        }
        Ok(())
    }
}

/// Most picked points a selection carries.
pub const MAX_POINTS: usize = 1000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Selection {
    pub faces: Vec<FacePick>,
    /// Added in design 0.2; senders of 0.1 leave it out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub points: Vec<PointPick>,
}

impl Selection {
    pub fn check(&self) -> Result<(), String> {
        if self.points.len() > MAX_POINTS {
            return Err(format!("{} picked points (at most {MAX_POINTS})", self.points.len()));
        }
        self.points.iter().try_for_each(PointPick::check)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Show {
    pub body: String,
    /// The [`Body::revision`] the values belong to.
    pub revision: u64,
    /// What is shown, for the legend: "von Mises stress".
    pub title: String,
    pub unit: String,
    /// The ends of the colour ramp.
    pub low: f64,
    pub high: f64,
    /// One per position; `null` where there is no value.
    pub values: Vec<Option<f32>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tetra() -> Body {
        Body {
            name: "Part".into(),
            revision: 1,
            positions: vec![0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            normals: vec![0.0; 12],
            triangles: vec![0, 2, 1, 0, 1, 3, 0, 3, 2, 1, 2, 3],
            tri_face: vec![0, 1, 2, 3],
            faces: (0..4).map(|i| Face { name: format!("F{i}"), plane_normal: None }).collect(),
        }
    }

    #[test]
    fn bodies_are_checked() {
        assert_eq!(tetra().check(), Ok(()));
        let mut b = tetra();
        b.triangles[0] = 9;
        assert!(b.check().unwrap_err().contains("out of range"));
        let mut b = tetra();
        b.tri_face[0] = 4;
        assert!(b.check().unwrap_err().contains("out of range"));
        let mut b = tetra();
        b.normals.pop();
        assert!(b.check().unwrap_err().contains("lengths"));
        let mut b = tetra();
        b.positions[0] = f64::NAN;
        assert!(b.check().unwrap_err().contains("finite"));
        let mut b = tetra();
        b.tri_face.pop();
        assert!(b.check().unwrap_err().contains("face tags"));
    }

    #[test]
    fn a_selection_without_points_is_the_old_one() {
        let old = r#"{"faces":[{"body":"B","face":2}]}"#;
        let s: Selection = serde_json::from_str(old).unwrap();
        assert!(s.points.is_empty());
        assert_eq!(serde_json::to_string(&s).unwrap(), old);
        let with = r#"{"faces":[],"points":[{"body":"B","position":[1.0,2.0,3.0],"normal":[0.0,0.0,1.0]}]}"#;
        let s: Selection = serde_json::from_str(with).unwrap();
        assert_eq!(s.check(), Ok(()));
        assert_eq!(s.points[0].face, None);
        assert_eq!(serde_json::to_string(&s).unwrap(), with);
    }

    #[test]
    fn hostile_points_are_refused() {
        assert!(serde_json::from_str::<Selection>(r#"{"faces":[],"points":[{"body":"B","position":[1,2],"normal":[0,0,1]}]}"#).is_err());
        assert!(serde_json::from_str::<Selection>(r#"{"faces":[],"points":[{"body":"B","position":[1,2,1e309],"normal":[0,0,1]}]}"#).is_err());
        let p = PointPick { body: "B".into(), face: None, position: [f64::INFINITY, 0.0, 0.0], normal: [0.0, 0.0, 1.0] };
        assert!(p.check().unwrap_err().contains("finite"));
        let many = Selection {
            faces: vec![],
            points: vec![PointPick { body: "B".into(), face: None, position: [0.0; 3], normal: [0.0, 0.0, 1.0] }; MAX_POINTS + 1],
        };
        assert!(many.check().unwrap_err().contains("at most"));
    }

    #[test]
    fn values_with_gaps_round_trip() {
        let s = Show { body: "Part".into(), revision: 1, title: "t".into(), unit: "MPa".into(), low: 0.0, high: 1.0, values: vec![Some(0.5), None] };
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains("null"));
        assert_eq!(serde_json::from_str::<Show>(&json).unwrap(), s);
    }
}
