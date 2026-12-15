use super::*;
use serde_json::{Value, json};

const FEED_URL: &str = "https://catalog.example/team/index.json";
const CODE: &[u8] = b"export default defineApp({tools:{}});";
const ASSET: &[u8] = &[0, 0x7f, 0xff];

fn file(path: &str, source: &str, bytes: &[u8]) -> Value {
    json!({
        "path": path, "source": source, "size": bytes.len(),
        "sha256": hex::encode(Sha256::digest(bytes)),
    })
}

fn index(files: Vec<Value>) -> Value {
    json!({
        "version": 1,
        "apps": [{
            "id": "sample", "title": "Sample app", "description": "A test app.",
            "release": "1.0.0", "native_format": NATIVE_FORMAT, "files": files,
        }],
    })
}

fn decode_index(index: &Value) -> Result<Catalog> {
    Catalog::decode(FEED_URL, &serde_json::to_vec(index).unwrap())
}

#[test]
fn first_party_assets_validate_against_their_reviewed_index() {
    let catalog = Catalog::bundled().unwrap();
    assert_eq!(catalog.origin(), &FeedOrigin::Bundled);
    let ids: Vec<_> = catalog
        .entries()
        .iter()
        .map(|app| app.id.as_str())
        .collect();
    assert_eq!(ids, ["ledger"]);
    let starters: Vec<_> = catalog
        .entries()
        .iter()
        .filter(|entry| entry.onboarding.is_some())
        .map(|entry| entry.id.as_str())
        .collect();
    assert_eq!(starters, ["ledger"]);
    for id in ids {
        let app = catalog.get(id).unwrap();
        let paths: Vec<_> = app.files().iter().map(Asset::path).collect();
        assert_eq!(paths, ["app.ts", "page.html"]);
        assert!(app.files().iter().all(|asset| asset.remote_url().is_none()));
        let source = catalog.bundled_source(id).unwrap();
        for (file, asset) in source.iter().zip(app.files()) {
            assert_eq!(file.path, asset.path());
            assert_eq!(file.bytes.len(), asset.size());
        }
    }
    let bad = index(vec![file("app.ts", "ledger/app.ts", CODE)]);
    assert!(matches!(
        Catalog::parse(&serde_json::to_vec(&bad).unwrap(), FeedOrigin::Bundled),
        Err(CatalogError::Invalid("bundled app identity"))
    ));
    assert!(matches!(
        catalog.get("missing"),
        Err(CatalogError::NotFound)
    ));
}

#[test]
fn custom_feed_resolves_relative_urls_and_checks_binary_bytes() {
    let catalog = decode_index(&index(vec![
        file("app.ts", "sample/app.ts", CODE),
        file("assets/raw.bin", "./sample/raw.bin", ASSET),
    ]))
    .unwrap();
    assert_eq!(
        catalog.origin(),
        &FeedOrigin::Remote(Url::parse(FEED_URL).unwrap())
    );
    let mut assets = catalog.get("sample").unwrap().files().iter();
    let code = assets.next().unwrap();
    assert_eq!(code.path(), "app.ts");
    assert_eq!(
        code.remote_url().unwrap().as_str(),
        "https://catalog.example/team/sample/app.ts"
    );
    assert_eq!(
        code.verify_download(code.remote_url().unwrap(), CODE.to_vec())
            .unwrap()
            .bytes,
        CODE
    );
    let asset = assets.next().unwrap();
    let same_origin = Url::parse("https://catalog.example:443/team/mirror/raw.bin").unwrap();
    assert_eq!(
        asset
            .verify_download(&same_origin, ASSET.to_vec())
            .unwrap()
            .bytes,
        ASSET
    );
    assert!(matches!(
        asset.verify_download(&same_origin, vec![1, 2, 3]),
        Err(CatalogError::SourceMismatch)
    ));
    assert!(matches!(
        asset.verify_download(&same_origin, vec![]),
        Err(CatalogError::SourceMismatch)
    ));
    let different_origin = Url::parse("https://alternate.example/raw.bin").unwrap();
    assert!(matches!(
        asset.verify_download(&different_origin, ASSET.to_vec()),
        Err(CatalogError::Invalid("download origin"))
    ));
}

#[test]
fn decoder_rejects_another_origin_and_untrusted_url_shapes() {
    let good = serde_json::to_vec(&index(vec![file("app.ts", "sample/app.ts", CODE)])).unwrap();
    for feed_url in [
        "http://catalog.example/team/index.json",
        "file:///tmp/index.json",
        "https://user:pass@catalog.example/team/index.json",
        "https://catalog.example/index.json#fragment",
    ] {
        assert!(matches!(
            Catalog::decode(feed_url, &good),
            Err(CatalogError::Invalid("feed URL"))
        ));
    }
    for source in [
        "//alternate.example/app.ts",
        "http://catalog.example/team/app.ts",
        "https://catalog.example:444/team/app.ts",
        "https://user@catalog.example/team/app.ts",
        "https://catalog.example/team/app.ts#fragment",
    ] {
        assert!(matches!(
            decode_index(&index(vec![file("app.ts", source, CODE)])),
            Err(CatalogError::Invalid("source origin"))
        ));
    }
}

#[test]
fn decoder_rejects_bad_formats_identities_and_paths_before_download() {
    let mut manifest = index(vec![file("app.ts", "sample/app.ts", CODE)]);
    manifest["version"] = json!(2);
    assert!(matches!(
        decode_index(&manifest),
        Err(CatalogError::UnsupportedCatalogVersion(2))
    ));
    manifest["version"] = json!(1);
    manifest["apps"][0]["native_format"] = json!(2);
    assert!(matches!(
        decode_index(&manifest),
        Err(CatalogError::UnsupportedNativeFormat(2))
    ));
    manifest["apps"][0]["native_format"] = json!(1);
    let repeated = manifest["apps"][0].clone();
    manifest["apps"].as_array_mut().unwrap().push(repeated);
    assert!(matches!(
        decode_index(&manifest),
        Err(CatalogError::Invalid("app ID"))
    ));

    for path in [
        "../app.ts",
        "/app.ts",
        "assets//image.bin",
        "assets\\image.bin",
    ] {
        assert!(matches!(
            decode_index(&index(vec![file(path, "sample/app.ts", CODE)])),
            Err(CatalogError::Invalid("source path"))
        ));
    }
    for files in [
        vec![
            file("app.ts", "sample/app.ts", CODE),
            file("APP.ts", "sample/extra.ts", CODE),
        ],
        vec![
            file("app.ts", "sample/app.ts", CODE),
            file("app.ts/extra", "sample/extra", ASSET),
        ],
        vec![
            file("app.ts", "sample/app.ts", CODE),
            file("Data/a", "sample/a", ASSET),
            file("data/b", "sample/b", ASSET),
        ],
        vec![file("readme.md", "sample/readme.md", CODE)],
    ] {
        assert!(decode_index(&index(files)).is_err());
    }
}

#[test]
fn declared_size_and_digest_are_bounded_and_required() {
    let oversized = vec![b' '; MAX_INDEX_BYTES + 1];
    assert!(matches!(
        Catalog::decode(FEED_URL, &oversized),
        Err(CatalogError::Invalid("index size"))
    ));
    let mut manifest = index(vec![file("app.ts", "sample/app.ts", CODE)]);
    manifest["apps"][0]["files"][0]["size"] = json!(MAX_PACKAGE_BYTES + 1);
    assert!(matches!(
        decode_index(&manifest),
        Err(CatalogError::Invalid("package size or source location"))
    ));
    manifest["apps"][0]["files"][0]["size"] = json!(CODE.len());
    manifest["apps"][0]["files"][0]["sha256"] = json!("not a SHA-256 digest");
    assert!(matches!(
        decode_index(&manifest),
        Err(CatalogError::Invalid("source digest"))
    ));
}

#[test]
fn remote_feeds_keep_their_origin_and_cannot_claim_bundled_ids() {
    let mut manifest = index(vec![file("app.ts", "sample/app.ts", CODE)]);
    manifest["apps"][0]["id"] = json!("ledger");
    assert!(matches!(
        decode_index(&manifest),
        Err(CatalogError::Invalid("reserved first-party app ID"))
    ));
    manifest["apps"][0]["id"] = json!("sample");
    manifest["apps"][0]["onboarding"] = json!("Install this app first.");
    assert!(matches!(
        decode_index(&manifest),
        Err(CatalogError::Invalid("onboarding entry"))
    ));
    manifest["apps"][0]
        .as_object_mut()
        .unwrap()
        .remove("onboarding");
    manifest["apps"][0]["title"] = json!("Wrong title \u{202e}");
    assert!(matches!(
        decode_index(&manifest),
        Err(CatalogError::Invalid("app title or description"))
    ));
}

#[test]
fn categories_are_optional_bounded_labels_for_listed_apps() {
    let mut feed = index(vec![file("app.ts", "app.ts", CODE)]);
    let original = decode_index(&feed).unwrap();
    assert!(original.get("sample").unwrap().category.is_none());
    feed["categories"] = json!({"sample":"Team chat"});
    assert!(matches!(
        decode_index(&feed),
        Err(CatalogError::UnsupportedCatalogVersion(1))
    ));
    feed["version"] = json!(2);
    let catalog = decode_index(&feed).unwrap();
    assert_eq!(
        catalog.get("sample").unwrap().category.as_deref(),
        Some("Team chat")
    );
    for categories in [
        json!({"other":"Chat"}),
        json!({"sample":" "}),
        json!({"sample":"Bad\nname"}),
        json!({"sample":"Bad\u{202e}name"}),
        json!({"sample":"a".repeat(65)}),
        json!({"sample":["Chat"]}),
    ] {
        feed["categories"] = categories;
        assert!(decode_index(&feed).is_err());
    }
}

#[test]
fn independent_release_metadata_is_validated() {
    let mut entry = index(vec![file("app.ts", "sample/app.ts", CODE)]);
    entry["apps"][0]["setup"] = json!("Connect an account.");
    let catalog = decode_index(&entry).unwrap();
    let app = catalog.get("sample").unwrap();
    assert_eq!(app.release.to_string(), "1.0.0");
    assert_eq!(app.setup.as_deref(), Some("Connect an account."));
    entry["apps"][0]["release"] = json!("latest");
    assert!(decode_index(&entry).is_err());
    entry["apps"][0]["release"] = json!("1.0.1");
    entry["apps"][0]["setup"] = json!("Bad\nname");
    assert!(decode_index(&entry).is_err());
}

#[test]
fn configured_catalog_origins_are_exact_and_safe_for_source_substitution() {
    let source = b"const origin = 'https://tenant.invalid'";
    for (config, accepted) in [
        (
            json!({"suffix": ".example.org"}),
            "https://team.example.org",
        ),
        (
            json!({"choices":["https://us.example.org"]}),
            "https://us.example.org",
        ),
        (json!({"custom": true}), "https://data.example.org"),
    ] {
        let mut feed = index(vec![file("app.ts", "app.ts", source)]);
        feed["apps"][0]["configuration"] = json!({"label":"Origin"});
        feed["apps"][0]["configuration"]
            .as_object_mut()
            .unwrap()
            .extend(config.as_object().unwrap().clone());
        let catalog = decode_index(&feed).unwrap();
        let entry = catalog.get("sample").unwrap();
        let mut files = [SourceFile {
            path: "app.ts".into(),
            bytes: source.to_vec(),
        }];
        assert!(entry.configure(&mut files, None).is_err());
        for value in [
            "http://team.example.org",
            "https://team.example.org/path",
            "https://team.example.org:9000",
            "https://team.example.org#x",
            "https://x@team.example.org",
            "https://a'.example.org",
            "https://127.0.0.1",
        ] {
            assert!(entry.configure(&mut files, Some(value)).is_err(), "{value}");
        }
        if config["custom"] != true {
            assert!(
                entry
                    .configure(&mut files, Some("https://team.example.org.invalid"))
                    .is_err()
            );
        }
        entry.configure(&mut files, Some(accepted)).unwrap();
        assert_eq!(
            files[0].bytes,
            format!("const origin = '{accepted}'").as_bytes()
        );
    }
}

#[test]
fn discovery_accepts_only_bounded_path_data_and_tool_names() {
    let mut entry = index(vec![file("app.ts", "app.ts", CODE)]);
    entry["apps"][0]["icon"] =
        json!({"width":24,"height":24,"paths":[{"fill":"#183aBC","d":"M0 0h24v24z"}]});
    entry["apps"][0]["capabilities"] = json!(["list_issues", "post_message"]);
    decode_index(&entry).unwrap();
    for (field, bad) in [
        ("width", json!(0)),
        ("height", json!(513)),
        ("href", json!("https://example.com")),
        ("paths", json!([])),
        ("paths", json!([{"fill":"url(#image)","d":"M1 1"}])),
        ("paths", json!([{"fill":"#111111","d":"<svg>"}])),
        (
            "paths",
            json!([{"fill":"#111111","d":"M0 0","onload":"bad"}]),
        ),
        ("paths", json!([{"fill":"#111111","d":"M".repeat(8193)}])),
    ] {
        let mut invalid = entry.clone();
        invalid["apps"][0]["icon"][field] = bad;
        assert!(decode_index(&invalid).is_err(), "{field}");
    }
    for bad in [
        json!([""]),
        json!(["read", "read"]),
        json!(["<a>"]),
        json!(["a".repeat(129)]),
    ] {
        let mut invalid = entry.clone();
        invalid["apps"][0]["capabilities"] = bad;
        assert!(decode_index(&invalid).is_err());
    }
}
