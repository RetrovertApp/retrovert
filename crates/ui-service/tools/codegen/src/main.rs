use std::path::{Path, PathBuf};

use api_gen::Config;
use api_gen::naming::Naming;

fn parse_out_root(default_root: &Path) -> PathBuf {
    let mut out_root = default_root.to_path_buf();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out-root" => {
                let dir = args.next().unwrap_or_else(|| {
                    eprintln!("missing path after --out-root");
                    std::process::exit(2);
                });
                out_root = PathBuf::from(dir);
            }
            other => {
                eprintln!("unknown argument: {other}");
                std::process::exit(2);
            }
        }
    }
    out_root
}

fn run_codegen(crate_root: &Path, out_root: &Path) -> Result<(usize, usize), String> {
    let config = Config {
        naming: Naming::new("Rv", "rv"),
        api_dir: crate_root.join("api"),
        c_include_root: Some(out_root.join("include/rv_ui")),
        c_include_prefix: Some("rv_ui".to_owned()),
        c_extern_c: true,
        c_layout_asserts: true,
        rust_dir: Some(out_root.join("src/sys/abi")),
        facade_dir: Some(out_root.join("src/generated/abi")),
        facade_raw_path: Some("crate::sys".to_owned()),
        vtable_host_dir: Some(out_root.join("src/host/abi")),
        vtable_host_raw_path: Some("crate::sys".to_owned()),
        vtable_host_shared_path: Some("crate::generated".to_owned()),
        vtable_service_trait: Some("crate::ServiceVtable".to_owned()),
        rust_root: Some("crate::sys".to_owned()),
        rust_allow_dead_code: true,
        gen_script: Some(
            "cargo run --manifest-path crates/ui-service/tools/codegen/Cargo.toml".to_owned(),
        ),
        ..Default::default()
    };

    let summary = api_gen::generate(&config).map_err(|err| format!("api_gen failed: {err}"))?;
    Ok((summary.modules, summary.exported_symbols))
}

fn main() {
    let crate_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("tools/codegen lives two levels below crates/ui-service")
        .to_path_buf();

    let out_root = parse_out_root(&crate_root);
    match run_codegen(&crate_root, &out_root) {
        Ok((modules, exported_symbols)) => {
            println!("api_gen: {modules} module(s), {exported_symbols} exported symbol(s)");
        }
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(1);
        }
    }
}
