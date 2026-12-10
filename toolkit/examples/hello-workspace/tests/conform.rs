//! Builds the add-in, packages it like a release (`craft-host-sim package`) and requires the
//! conformance suite, with this example's scenario, to pass.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;

use craft_host_sim::{conform, package};

#[test]
fn the_packaged_example_passes_craft_conform() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"));
    // A private parent: the launch check refuses an add-in under a folder others can write (/tmp on Linux).
    let root = package::private_temp_dir("example-hello-workspace").unwrap();
    let out = root.join("addin");
    let packaged = package::package(source, Path::new(env!("CARGO_BIN_EXE_hello-workspace")), &out, &[]).unwrap();
    assert!(packaged.files >= 2, "the program and the README are listed");
    let options = conform::Options { script: Some(source.join("conform.json")), ..conform::Options::default() };
    let report = conform::run(&out, &options);
    println!("{}", report.to_text());
    assert!(report.passed(), "{}", report.to_text());
    // Packaged with a files list: no warnings about it, and nothing skipped for want of local-1.
    assert_eq!(report.count(conform::Outcome::Warn), 0, "{}", report.to_text());
    assert!(report.find("handshake over local-1").is_some_and(|c| c.outcome == conform::Outcome::Pass));
    assert!(report.find("handshake over stdio-1").is_some_and(|c| c.outcome == conform::Outcome::Pass));
    let _ = std::fs::remove_dir_all(&root);
}
