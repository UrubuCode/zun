//! Measures how many `MethodDef`s carry a signature blob, and checks that every
//! signature present agrees with its body frame (the module verifier does the
//! agreement check; this prints the coverage number it cannot report).
//!
//! Run: `cargo test --release -j 1 -p zun_vm --test signature_coverage -- --ignored --nocapture`

use zun_module::Module;

fn coverage(label: &str, module: &Module) -> (usize, usize) {
    let total = module.tables.method_defs.len();
    let with_body = module
        .tables
        .method_defs
        .iter()
        .filter(|m| m.body_offset != u32::MAX)
        .count();
    let signed = module
        .tables
        .method_defs
        .iter()
        .filter(|m| m.signature.0 != 0)
        .count();
    let signed_with_body = module
        .tables
        .method_defs
        .iter()
        .filter(|m| m.signature.0 != 0 && m.body_offset != u32::MAX)
        .count();
    println!(
        "COVERAGE {label}: {signed}/{total} MethodDefs signed ({signed_with_body}/{with_body} of those with a body)"
    );
    for (i, m) in module.tables.method_defs.iter().enumerate() {
        if m.signature.0 == 0 {
            println!("  UNSIGNED #{} `{}` body={}", i + 1, module.strings.get(m.name), m.body_offset != u32::MAX);
        }
    }
    assert_eq!(zun_vm::verify_module(module), Ok(()), "{label} must verify");
    (signed, total)
}

#[test]
#[ignore = "measurement, prints the signature coverage of the prelude and fixtures"]
fn signature_coverage_of_prelude_and_fixtures() {
    let (_, prelude) = zun_compiler::compile_prelude().expect("prelude compiles");
    coverage("prelude", &prelude);

    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests");
    let mut fixtures = Vec::new();
    for dir in ["array", "classes", "collections", "console"] {
        let Ok(entries) = std::fs::read_dir(root.join(dir)) else { continue };
        let mut files: Vec<_> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "ts"))
            .collect();
        files.sort();
        fixtures.extend(files.into_iter().take(2));
    }
    for path in fixtures {
        let source = std::fs::read_to_string(&path).unwrap();
        match zun_compiler::compile(&source) {
            Ok(module) => {
                coverage(&path.file_name().unwrap().to_string_lossy(), &module);
            }
            Err(_) => println!("COVERAGE {}: does not compile standalone, skipped", path.display()),
        }
    }
}
