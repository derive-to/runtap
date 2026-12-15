mod directory;
pub mod search;
pub(crate) mod web;
pub(crate) use directory::suggested;

use crate::apps::{
    MAX_SOURCE_BYTES as MAX_PACKAGE_BYTES, MAX_SOURCE_FILES, SourceFile, SourcePaths,
    valid_app_id_syntax,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use url::Url;
pub(crate) use web::routes;

pub(crate) fn load_local() -> Result<Catalog> {
    if std::env::var_os("RUNTAP_CATALOG_DIR").is_some() {
        directory::load()
    } else {
        Catalog::bundled()
    }
}

pub(crate) fn load_source(catalog: &Catalog, id: &str) -> Result<Vec<SourceFile>> {
    match catalog.origin() {
        FeedOrigin::Directory => directory::source(catalog.get(id)?),
        FeedOrigin::Bundled => catalog.bundled_source(id),
        FeedOrigin::Remote(_) => Err(CatalogError::SourceMismatch),
    }
}

const NATIVE_FORMAT: u32 = 1;
const MAX_INDEX_BYTES: usize = 512 * 1024;
const BUNDLED_INDEX: &[u8] = include_bytes!("../../catalog/index.json");
include!(concat!(env!("OUT_DIR"), "/catalog_assets.rs"));

pub type Result<T> = std::result::Result<T, CatalogError>;

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("invalid catalog index: {0}")]
    Json(#[source] serde_json::Error),
    #[error("invalid catalog {0}")]
    Invalid(&'static str),
    #[error("unsupported catalog version {0}")]
    UnsupportedCatalogVersion(u32),
    #[error("unsupported native app format {0}")]
    UnsupportedNativeFormat(u32),
    #[error("catalog entry not found")]
    NotFound,
    #[error("app source does not match the catalog index")]
    SourceMismatch,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FeedOrigin {
    Directory,
    Bundled,
    Remote(Url),
}

#[derive(Debug)]
pub struct Catalog {
    origin: FeedOrigin,
    entries: Vec<Entry>,
    digest: String,
}

#[derive(Debug)]
pub struct Entry {
    pub id: String,
    pub title: String,
    pub category: Option<String>,
    icon: Option<Icon>,
    pub(crate) capabilities: Vec<String>,
    pub(crate) without_account: Vec<String>,
    pub description: String,
    pub onboarding: Option<String>,
    pub release: semver::Version,
    pub setup: Option<String>,
    pub configuration: Option<Configuration>,
    files: Vec<Asset>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Icon {
    width: u16,
    height: u16,
    paths: Vec<IconPath>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct IconPath {
    fill: String,
    d: String,
}

impl Icon {
    fn valid(&self) -> bool {
        (1..=512).contains(&self.width)
            && (1..=512).contains(&self.height)
            && (1..=8).contains(&self.paths.len())
            && self.paths.iter().map(|path| path.d.len()).sum::<usize>() <= 16 * 1024
            && self.paths.iter().all(|path| {
                path.fill
                    .strip_prefix('#')
                    .is_some_and(|rgb| rgb.len() == 6 && rgb.bytes().all(|b| b.is_ascii_hexdigit()))
                    && path.d.starts_with(['M', 'm'])
                    && path.d.len() <= 8192
                    && path
                        .d
                        .bytes()
                        .all(|b| b"MmZzLlHhVvCcSsQqTtAa0123456789., +-".contains(&b))
            })
    }
}

#[derive(Debug)]
pub struct Asset {
    path: String,
    location: Location,
    digest: [u8; 32],
    size: usize,
}

#[derive(Debug)]
enum Location {
    Directory(String),
    Bundled(&'static [u8]),
    Remote(Url),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    version: u32,
    apps: Vec<IndexEntry>,
    #[serde(default)]
    categories: HashMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IndexEntry {
    icon: Option<Icon>,
    #[serde(default)]
    capabilities: Vec<String>,
    #[serde(default)]
    without_account: Vec<String>,
    id: String,
    title: String,
    description: String,
    onboarding: Option<String>,
    release: String,
    setup: Option<String>,
    configuration: Option<Configuration>,
    native_format: u32,
    files: Vec<IndexAsset>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IndexAsset {
    path: String,
    source: String,
    sha256: String,
    size: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
pub struct Release {
    pub feed: String,
    pub entry: String,
    pub release: String,
    pub origin: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Configuration {
    label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    suffix: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    choices: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    custom: bool,
}

fn https_origin(value: &str) -> bool {
    Url::parse(value).is_ok_and(|url| {
        allowed_https(&url)
            && url.origin().ascii_serialization() == value
            && url.domain().is_some()
            && url.port().is_none()
            && url.host_str().is_some_and(|host| {
                host.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.'))
            })
    })
}

impl Configuration {
    fn validate(&self) -> Result<()> {
        let valid = match &self.suffix {
            Some(suffix) => {
                !self.custom
                    && self.choices.is_empty()
                    && suffix.starts_with('.')
                    && https_origin(&format!("https://example{suffix}"))
            }
            None if self.custom => self.choices.is_empty(),
            None => {
                (1..=16).contains(&self.choices.len())
                    && self.choices.iter().all(|url| https_origin(url))
            }
        };
        if !valid || !display_text(&self.label, 80) {
            return Err(CatalogError::Invalid("domain configuration"));
        }
        Ok(())
    }

    fn accepts(&self, origin: &str) -> bool {
        https_origin(origin)
            && match &self.suffix {
                Some(suffix) => origin.ends_with(suffix),
                None => self.custom || self.choices.iter().any(|url| url == origin),
            }
    }
}

pub(crate) fn public_feed(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|_| CatalogError::Invalid("feed URL"))?;
    if !allowed_https(&url) || url.query().is_some() || raw.len() > 2048 {
        return Err(CatalogError::Invalid("feed URL"));
    }
    Ok(url)
}

impl Catalog {
    pub fn bundled() -> Result<Self> {
        Self::parse(BUNDLED_INDEX, FeedOrigin::Bundled)
    }

    pub fn decode(feed_url: &str, bytes: &[u8]) -> Result<Self> {
        let feed_url = public_feed(feed_url)?;
        Self::parse(bytes, FeedOrigin::Remote(feed_url))
    }

    pub fn origin(&self) -> &FeedOrigin {
        &self.origin
    }

    pub fn digest(&self) -> &str {
        &self.digest
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn get(&self, id: &str) -> Result<&Entry> {
        self.entries
            .iter()
            .find(|app| app.id == id)
            .ok_or(CatalogError::NotFound)
    }

    pub fn bundled_source(&self, id: &str) -> Result<Vec<SourceFile>> {
        self.get(id)?
            .files
            .iter()
            .map(|file| match file.location {
                Location::Bundled(bytes) => file.verified(bytes.to_vec()),
                _ => Err(CatalogError::Invalid("bundled asset")),
            })
            .collect()
    }

    fn parse(bytes: &[u8], origin: FeedOrigin) -> Result<Self> {
        let bundled = origin == FeedOrigin::Bundled;
        if bytes.len() > MAX_INDEX_BYTES {
            return Err(CatalogError::Invalid("index size"));
        }
        let mut index: Index = serde_json::from_slice(bytes).map_err(CatalogError::Json)?;
        let expected = if index.categories.is_empty() { 1 } else { 2 };
        if index.version != expected {
            return Err(CatalogError::UnsupportedCatalogVersion(index.version));
        }
        if index.apps.len() > 512 {
            return Err(CatalogError::Invalid("app count"));
        }
        let reserved = match bundled {
            false => serde_json::from_slice::<Index>(BUNDLED_INDEX)
                .map_err(CatalogError::Json)?
                .apps
                .into_iter()
                .map(|app| app.id)
                .collect::<HashSet<_>>(),
            true => HashSet::new(),
        };
        let mut ids = HashSet::new();
        let mut onboarding = false;
        let mut entries = Vec::with_capacity(index.apps.len());
        for app in index.apps {
            if !valid_app_id_syntax(&app.id) || !ids.insert(app.id.clone()) {
                return Err(CatalogError::Invalid("app ID"));
            }
            if reserved.contains(&app.id) {
                return Err(CatalogError::Invalid("reserved first-party app ID"));
            }
            if app.native_format != NATIVE_FORMAT {
                return Err(CatalogError::UnsupportedNativeFormat(app.native_format));
            }
            if app.icon.as_ref().is_some_and(|icon| !icon.valid()) {
                return Err(CatalogError::Invalid("app icon"));
            }
            let mut names = HashSet::new();
            if app.capabilities.len() > 128
                || app.capabilities.iter().any(|name| {
                    !(1..=128).contains(&name.len())
                        || !names.insert(name)
                        || !name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                })
                || app.without_account.iter().any(|name| !names.remove(name))
            {
                return Err(CatalogError::Invalid("app capabilities"));
            }
            if !display_text(&app.title, 80) || !display_text(&app.description, 400) {
                return Err(CatalogError::Invalid("app title or description"));
            }
            let category = index.categories.remove(&app.id);
            if category
                .as_ref()
                .is_some_and(|text| !display_text(text, 64))
            {
                return Err(CatalogError::Invalid("app category"));
            }
            if let Some(text) = &app.onboarding {
                if !bundled || onboarding || !display_text(text, 400) {
                    return Err(CatalogError::Invalid("onboarding entry"));
                }
                onboarding = true;
            }
            if app
                .setup
                .as_ref()
                .is_some_and(|text| !display_text(text, 400))
            {
                return Err(CatalogError::Invalid("setup instructions"));
            }
            let release: semver::Version = app
                .release
                .parse()
                .map_err(|_| CatalogError::Invalid("release version"))?;
            if !release.pre.is_empty() || !release.build.is_empty() {
                return Err(CatalogError::Invalid("release version"));
            }
            if let Some(config) = &app.configuration {
                config.validate()?;
            }
            let files = parse_files(&app.id, app.files, &origin)?;
            entries.push(Entry {
                id: app.id,
                title: app.title,
                category,
                icon: app.icon,
                capabilities: app.capabilities,
                without_account: app.without_account,
                description: app.description,
                onboarding: app.onboarding,
                release,
                setup: app.setup,
                configuration: app.configuration,
                files,
            });
        }
        if !index.categories.is_empty() {
            return Err(CatalogError::Invalid("category app ID"));
        }
        if bundled && !onboarding {
            return Err(CatalogError::Invalid("onboarding entry"));
        }
        Ok(Self {
            origin,
            entries,
            digest: hex::encode(Sha256::digest(bytes)),
        })
    }
}

impl Entry {
    pub fn configure(&self, files: &mut [SourceFile], origin: Option<&str>) -> Result<()> {
        let invalid = || CatalogError::Invalid("installation origin");
        let value = match (&self.configuration, origin) {
            (None, None) => return Ok(()),
            (Some(config), Some(value)) if config.accepts(value) => value,
            _ => return Err(invalid()),
        };
        let entry = files
            .iter_mut()
            .find(|f| f.path == "app.ts")
            .ok_or_else(invalid)?;
        let template = std::str::from_utf8(&entry.bytes).map_err(|_| invalid())?;
        if !template.contains("https://tenant.invalid") {
            return Err(invalid());
        }
        entry.bytes = template
            .replace("https://tenant.invalid", value)
            .into_bytes();
        Ok(())
    }

    pub fn files(&self) -> &[Asset] {
        &self.files
    }
}

impl Asset {
    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn size(&self) -> usize {
        self.size
    }

    pub fn remote_url(&self) -> Option<&Url> {
        match &self.location {
            Location::Bundled(_) | Location::Directory(_) => None,
            Location::Remote(url) => Some(url),
        }
    }

    pub fn verify_download(&self, final_url: &Url, bytes: Vec<u8>) -> Result<SourceFile> {
        let expected = self
            .remote_url()
            .ok_or(CatalogError::Invalid("download location"))?;
        if !allowed_https(final_url) || final_url.origin() != expected.origin() {
            return Err(CatalogError::Invalid("download origin"));
        }
        self.verified(bytes)
    }

    fn verified(&self, bytes: Vec<u8>) -> Result<SourceFile> {
        if bytes.len() != self.size {
            return Err(CatalogError::SourceMismatch);
        }
        let actual: [u8; 32] = Sha256::digest(&bytes).into();
        if actual != self.digest {
            return Err(CatalogError::SourceMismatch);
        }
        Ok(SourceFile {
            path: self.path.clone(),
            bytes,
        })
    }
}

fn parse_files(id: &str, files: Vec<IndexAsset>, base: &FeedOrigin) -> Result<Vec<Asset>> {
    if files.is_empty() || files.len() > MAX_SOURCE_FILES {
        return Err(CatalogError::Invalid("file count"));
    }
    let mut total = 0usize;
    let mut paths = SourcePaths::default();
    let mut result = Vec::with_capacity(files.len());
    for file in &files {
        paths
            .insert(&file.path, "", "source directory spelling")
            .map_err(CatalogError::Invalid)?;
        total = total.saturating_add(file.size);
        if total > MAX_PACKAGE_BYTES || file.source.is_empty() || file.source.len() > 2048 {
            return Err(CatalogError::Invalid("package size or source location"));
        }
        if *base == FeedOrigin::Bundled
            && file.source.split_once('/') != Some((id, file.path.as_str()))
        {
            return Err(CatalogError::Invalid("bundled app identity"));
        }
        let mut digest = [0; 32];
        hex::decode_to_slice(&file.sha256, &mut digest)
            .map_err(|_| CatalogError::Invalid("source digest"))?;
        result.push(Asset {
            path: file.path.clone(),
            location: resolve_location(base, &file.source)?,
            digest,
            size: file.size,
        });
    }
    paths.check_overlap().map_err(CatalogError::Invalid)?;
    if !files
        .iter()
        .any(|file| file.path == "app.ts" && file.size > 0)
    {
        return Err(CatalogError::Invalid("native entrypoint"));
    }
    Ok(result)
}

fn resolve_location(base: &FeedOrigin, source: &str) -> Result<Location> {
    if *base == FeedOrigin::Directory {
        return Ok(Location::Directory(source.into()));
    }
    if let FeedOrigin::Remote(base) = base {
        let url = base
            .join(source)
            .map_err(|_| CatalogError::Invalid("source URL"))?;
        if !allowed_https(&url) || url.origin() != base.origin() {
            return Err(CatalogError::Invalid("source origin"));
        }
        return Ok(Location::Remote(url));
    }
    let index = BUNDLED_FILES
        .binary_search_by_key(&source, |&(name, _)| name)
        .map_err(|_| CatalogError::Invalid("bundled source"))?;
    let (_, bytes) = BUNDLED_FILES[index];
    Ok(Location::Bundled(bytes))
}

fn allowed_https(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
}

fn display_text(text: &str, limit: usize) -> bool {
    !text.trim().is_empty()
        && text.len() <= limit
        && !text.chars().any(|c| {
            c.is_control()
                || matches!(c, '\u{061c}' | '\u{200b}' | '\u{200e}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
        })
}

#[cfg(test)]
mod tests;
