//! "Open in FieldCraft": the stress study as a `.fieldcraft` file on the saved design, then the
//! standalone app started on it (argv only). Without the app the file is still saved and said so.

use std::path::{Path, PathBuf};

use craft_addin::craft_channel::message::{Failure, Remedy};
use craft_addin::refuse;
use fieldcraft_io::{Geometry, JournalHeader, SourceFile, View};
use fieldcraft_model::Model;

#[derive(Debug)]
pub struct Handed {
    pub file: PathBuf,
    pub started: Option<PathBuf>,
}

/// Where the standalone app is: `FIELDCRAFT_APP`, then the usual install folders.
pub fn find_app() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("FIELDCRAFT_APP").map(PathBuf::from).filter(|p| p.is_file()) {
        return Some(p);
    }
    let exe = if cfg!(windows) { "fieldcraft.exe" } else { "fieldcraft" };
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        dirs.push(Path::new(&local).join("Programs").join("FieldCraft"));
    }
    if let Some(pf) = std::env::var_os("ProgramFiles") {
        dirs.push(Path::new(&pf).join("FieldCraft"));
    }
    dirs.extend(["/usr/bin", "/usr/local/bin", "/Applications/FieldCraft.app/Contents/MacOS"].map(PathBuf::from));
    dirs.into_iter().map(|d| d.join(exe)).find(|p| p.is_file())
}

/// Writes the study beside the design (`<design>.fieldcraft`) and starts FieldCraft on it.
pub fn open(model: &Model, design: Option<&str>) -> Result<Handed, Failure> {
    let Some(design) = design else {
        return Err(refuse("fieldcraft.handoff.unsaved", "Save the design first: FieldCraft opens the study on the saved design.", "design"));
    };
    let file = open_without_app(model, design)?;
    let Some(app) = find_app() else {
        return Ok(Handed { file, started: None });
    };
    std::process::Command::new(&app).arg(&file).spawn().map_err(|e| Failure::Refusal {
        code: craft_addin::craft_channel::message::Code::refused(),
        message: format!("The study is saved at {}, but FieldCraft did not start: {e}", file.display()),
        remedy: Remedy::OpenStandalone,
        detail: None,
    })?;
    Ok(Handed { file, started: Some(app) })
}

/// The `.fieldcraft` file beside the design; its path.
fn open_without_app(model: &Model, design: &str) -> Result<PathBuf, Failure> {
    let design = Path::new(design);
    let bytes = std::fs::read(design).map_err(|e| refuse("fieldcraft.handoff.read", &format!("The design could not be read: {e}"), "design"))?;
    let source = SourceFile::of(design.to_string_lossy().into_owned(), &bytes)
        .map_err(|e| refuse("fieldcraft.handoff.source", &format!("The design cannot be referenced: {e}"), "design"))?;
    let geometry = Geometry { design: Some(source), ..Geometry::default() };
    let out = fieldcraft_io::write(model, &geometry, &[], &JournalHeader::default(), &View::default())
        .map_err(|e| refuse("fieldcraft.handoff.write", &format!("The study could not be written: {e}"), ""))?;
    let file = design.with_extension("fieldcraft");
    std::fs::write(&file, out).map_err(|e| refuse("fieldcraft.handoff.write", &format!("{} could not be written: {e}", file.display()), ""))?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_study_file_reads_back_to_the_same_model() {
        let dir = std::env::temp_dir().join(format!("fieldcraft-handoff-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let design = dir.join("bar.solidcraft");
        std::fs::write(&design, b"{\"design\": \"stand-in bytes\"}").unwrap();
        let body = crate::tests::bar();
        let study = crate::stress::Study { fixed: vec!["F0".into()], loaded: vec!["F1".into()], ..crate::stress::Study::default() };
        let model = crate::stress::model(&body, &study).unwrap();
        let handed = open_without_app(&model, design.to_str().unwrap()).unwrap();
        assert_eq!(handed, dir.join("bar.fieldcraft"));
        let back = fieldcraft_io::read(&std::fs::read(&handed).unwrap()).unwrap();
        assert_eq!(back.model, model);
        assert_eq!(back.geometry.design.unwrap().path(), design.to_string_lossy());
        assert!(open(&model, None).unwrap_err().message().contains("Save the design"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
