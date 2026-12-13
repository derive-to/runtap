use std::{
    collections::BTreeSet,
    env, fs,
    path::{Component, Path, PathBuf},
    process::Command,
};

fn runner_pins() {
    println!("cargo:rerun-if-changed=deploy/runner.json");
    let os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").unwrap().as_str() {
        "aarch64" => "arm64",
        "x86_64" => "amd64",
        _ => return,
    };
    let pins: serde_json::Value = serde_json::from_str(include_str!("deploy/runner.json")).unwrap();
    if let Some(assets) = pins[format!("{os}-{arch}")].as_object() {
        for (name, asset) in assets {
            let hash = asset["sha256"].as_str().expect("runner checksum");
            assert!(hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()));
            println!("cargo:rustc-env=RUNTAP_{}_SHA={hash}", name.to_uppercase());
        }
    }
}

fn main() {
    println!("cargo:rerun-if-env-changed=RUNTAP_REVISION");
    let revision = env::var("RUNTAP_REVISION").unwrap_or_default();
    let build = if revision.is_empty() {
        "dev"
    } else {
        assert!(
            revision.len() == 40 && revision.bytes().all(|b| b.is_ascii_hexdigit()),
            "RUNTAP_REVISION must be a full Git commit hash"
        );
        &revision[..12]
    };
    println!(
        "cargo:rustc-env=RUNTAP_VERSION={}+{build}",
        env!("CARGO_PKG_VERSION")
    );
    runner_pins();
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    println!("cargo:rerun-if-changed=web");
    let dist = if root.join("web/package.json").is_file() {
        let status = Command::new("node")
            .arg("web/build.mjs")
            .status()
            .expect("Install Node.js 24 and npm to build the dashboard");
        assert!(status.success(), "Dashboard build failed");
        out.join("dist")
    } else {
        // Docker builds the dashboard in its own Node stage.
        root.join("web/dist")
    };
    println!("cargo:rustc-env=RUNTAP_DIST={}", dist.display());
    let mut assets: Vec<_> = fs::read_dir(dist.join("assets"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assets.sort_unstable();
    let mut source = String::from("static ASSETS: &[(&str, &str, &[u8])] = &[\n");
    for path in assets {
        let name = path.file_name().unwrap().to_str().unwrap();
        let content_type = match path.extension().and_then(|extension| extension.to_str()) {
            Some("js") => "text/javascript; charset=utf-8",
            Some("svg") => "image/svg+xml",
            Some("css") => "text/css; charset=utf-8",
            _ => panic!("Unsupported dashboard asset: {}", path.display()),
        };
        source.push_str(&format!(
            "    ({name:?}, {content_type:?}, include_bytes!({path:?})),\n"
        ));
    }
    source.push_str("];\n");
    fs::write(out.join("dashboard_assets.rs"), source).unwrap();
    bundle_catalog(&root.join("catalog"), &out);
}

fn bundle_catalog(catalog: &Path, out: &Path) {
    println!("cargo:rerun-if-changed=catalog/index.json");
    let catalog = catalog.canonicalize().unwrap();
    let index: serde_json::Value =
        serde_json::from_slice(&fs::read(catalog.join("index.json")).unwrap()).unwrap();
    let sources = index["apps"]
        .as_array()
        .expect("catalog apps")
        .iter()
        .flat_map(|app| app["files"].as_array().expect("catalog files"))
        .map(|file| file["source"].as_str().expect("catalog source"))
        .collect::<BTreeSet<_>>();
    let mut bundled = String::from("static BUNDLED_FILES: &[(&str, &[u8])] = &[\n");
    for name in sources {
        let path = Path::new(name);
        assert!(
            path.components()
                .all(|part| matches!(part, Component::Normal(_))),
            "Catalog source must be a relative file path: {name}"
        );
        let source = catalog.join(path);
        println!("cargo:rerun-if-changed={}", source.display());
        let source = source.canonicalize().unwrap();
        assert!(
            source.starts_with(&catalog) && source.is_file(),
            "Catalog source must be a file inside the catalog: {name}"
        );
        bundled.push_str(&format!("    ({name:?}, include_bytes!({source:?})),\n"));
    }
    bundled.push_str("];\n");
    fs::write(out.join("catalog_assets.rs"), bundled).unwrap();
}
