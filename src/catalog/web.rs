use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use url::Url;

use crate::{
    access::Principal,
    apps::{SourceFile, Version, runtime::AppRuntime},
    net::PublicHttp,
    service::HostState,
    service::api::{ApiError, Reply},
};

use super::{Catalog, CatalogError, FeedOrigin};

#[derive(Deserialize)]
struct Feed {
    #[serde(default)]
    suggested: bool,
    feed: Option<String>,
}

#[derive(Clone, Deserialize, serde::Serialize)]
pub(crate) struct Install {
    pub(crate) feed: Option<String>,
    pub(crate) entry: String,
    pub(crate) id: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    suggest_id: bool,
    pub(crate) index_digest: Option<String>,
    pub(crate) reviewed: Option<String>,
    pub(crate) origin: Option<String>,
}

pub(crate) fn install_id(
    state: &HostState,
    actor: &Principal,
    entry: &str,
    requested: Option<&str>,
) -> Reply<String> {
    let mut id = requested.unwrap_or(entry).to_owned();
    if !crate::apps::valid_app_id(&id) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "Use a valid app ID."));
    }
    for number in 2u32.. {
        if state.accounts.app_id_available(&id, actor)?
            && !state
                .apps
                .database_path_occupied(&id)
                .map_err(|_| ApiError::internal())?
        {
            return Ok(id);
        }
        if requested.is_some() {
            break;
        }
        let suffix = format!("-{number}");
        id = format!("{}{suffix}", &entry[..entry.len().min(64 - suffix.len())]);
    }
    Err(ApiError(
        StatusCode::CONFLICT,
        "App ID unavailable. Choose a new ID and review again.",
    ))
}

impl Install {
    pub(crate) async fn select(
        state: &HostState,
        entry: &str,
        id: &str,
        origin: Option<String>,
    ) -> Reply<(Self, Catalog)> {
        let bundled = Catalog::bundled().map_err(catalog_issue)?;
        let (feed, index) = if bundled.get(entry).is_ok() {
            (None, bundled)
        } else {
            let feed = super::suggested().ok_or_else(ApiError::not_found)?;
            let index = catalog(&state.public_http, Some(&feed)).await?;
            index.get(entry).map_err(catalog_issue)?;
            (Some(feed), index)
        };
        Ok((
            Self {
                feed,
                entry: entry.into(),
                id: id.into(),
                suggest_id: false,
                origin,
                index_digest: Some(index.digest().to_owned()),
                reviewed: None,
            },
            index,
        ))
    }
}

pub(crate) fn routes() -> Router<HostState> {
    Router::new()
        .route("/api/catalog", get(list))
        .route("/api/catalog/install", post(install))
        .route("/api/catalog/inspect", post(inspect))
        .route("/api/catalog/update", post(update))
}

async fn list(
    State(state): State<HostState>,
    _: Principal,
    Query(input): Query<Feed>,
) -> Reply<Json<Vec<Value>>> {
    let feed = if input.suggested {
        let Some(feed) = super::suggested() else {
            return Ok(Json(vec![]));
        };
        Some(feed)
    } else {
        input.feed
    };
    let catalog = catalog(&state.public_http, feed.as_deref()).await?;
    Ok(Json(
        catalog
            .entries()
            .iter()
            .map(|entry| {
                let mut listing = json!({
                    "id": entry.id, "title": entry.title,
                    "description": entry.description, "index_digest": catalog.digest(),
                    "release": entry.release.to_string(), "setup":entry.setup, "configuration":entry.configuration,
                });
                if let Some(category) = &entry.category {
                    listing["category"] = json!(category);
                }
                if let Some(icon) = &entry.icon {
                    listing["icon"] = json!(icon);
                }
                if !entry.capabilities.is_empty() {
                    listing["capabilities"] = json!(entry.capabilities);
                }
                if let Some(onboarding) = &entry.onboarding {
                    listing["onboarding"] = json!(onboarding);
                }
                if !entry.without_account.is_empty() {
                    listing["without_account"] = json!(entry.without_account);
                }
                if input.suggested {
                    listing["feed"] = json!(feed);
                }
                listing
            })
            .collect(),
    ))
}

pub(crate) async fn install(
    State(state): State<HostState>,
    actor: Principal,
    Json(input): Json<Install>,
) -> Reply<Json<Value>> {
    let runtime = state.runtime()?;
    let (catalog, files, release) = download(&state, &input).await?;
    if release.is_some() && input.reviewed.is_none() {
        return Err(review_changed());
    }
    let id = install_id(
        &state,
        &actor,
        &input.entry,
        (!input.suggest_id).then_some(input.id.as_str()),
    )?;
    let version = install_source(
        &state,
        runtime,
        &actor,
        &id,
        files,
        release,
        input.reviewed.as_deref(),
    )
    .await?;
    let revision = &version.source_revision;
    let origin = match catalog.origin() {
        FeedOrigin::Directory => super::directory::FEED.to_owned(),
        FeedOrigin::Bundled => "bundled".to_owned(),
        FeedOrigin::Remote(url) => url.origin().ascii_serialization(),
    };
    Ok(Json(
        json!({"id":id,"version":version,"source": {"origin":origin,"entry":input.entry,"index_digest":catalog.digest(),"revision":revision}}),
    ))
}

async fn download(
    state: &HostState,
    input: &Install,
) -> Reply<(Catalog, Vec<SourceFile>, Option<super::Release>)> {
    if !crate::apps::valid_app_id(&input.id) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "Use a valid app ID."));
    }
    if input.feed.is_some()
        && Catalog::bundled()
            .map_err(catalog_issue)?
            .get(&input.id)
            .is_ok()
    {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "That ID belongs to the bundled catalog.",
        ));
    }
    let catalog = catalog(&state.public_http, input.feed.as_deref()).await?;
    if (input.feed.is_some() || input.index_digest.is_some())
        && input.index_digest.as_deref() != Some(catalog.digest())
    {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "The catalog changed. Reload it before installing.",
        ));
    }
    let entry = catalog.get(&input.entry).map_err(catalog_issue)?;
    let mut files = match catalog.origin() {
        FeedOrigin::Bundled => catalog.bundled_source(&entry.id).map_err(catalog_issue)?,
        FeedOrigin::Directory => super::directory::source(entry).map_err(catalog_issue)?,
        FeedOrigin::Remote(_) => {
            let mut files = Vec::with_capacity(entry.files().len());
            for asset in entry.files() {
                let url = asset
                    .remote_url()
                    .ok_or_else(|| catalog_issue(CatalogError::SourceMismatch))?;
                let bytes = fetch(
                    &state.public_http,
                    url,
                    asset.size(),
                    "The catalog asset is unavailable.",
                )
                .await?;
                files.push(asset.verify_download(url, bytes).map_err(catalog_issue)?);
            }
            files
        }
    };
    entry
        .configure(&mut files, input.origin.as_deref())
        .map_err(|_| {
            ApiError(
                StatusCode::BAD_REQUEST,
                "Choose a valid HTTPS service origin.",
            )
        })?;
    let release = input.feed.as_ref().map(|feed| super::Release {
        feed: feed.clone(),
        entry: entry.id.clone(),
        release: entry.release.to_string(),
        origin: input.origin.clone(),
    });
    Ok((catalog, files, release))
}

async fn inspect(
    State(state): State<HostState>,
    actor: Principal,
    Json(mut install): Json<Install>,
) -> Reply<Json<Value>> {
    if install.suggest_id {
        install.id = install_id(&state, &actor, &install.entry, None)?;
    }
    let mut manifest = preview(&state, &install).await?;
    manifest["install_id"] = json!(install.id);
    Ok(Json(manifest))
}

pub(crate) async fn preview(state: &HostState, input: &Install) -> Reply<Value> {
    let (_, files, release) = download(state, input).await?;
    let build = state.runtime()?.catalog_build(&files).await?;
    let reviewed = build.catalog_review(&input.id, release.as_ref())?;
    let mut manifest = build.manifest;
    manifest["reviewed"] = json!(reviewed);
    Ok(manifest)
}

#[derive(Deserialize)]
struct Update {
    #[serde(flatten)]
    install: Install,
    active: String,
}

async fn update(
    State(state): State<HostState>,
    actor: Principal,
    Json(Update {
        install: input,
        active,
    }): Json<Update>,
) -> Reply<impl IntoResponse> {
    let id = input.id.clone();
    if !state.accounts.can_edit(&id, &actor)? {
        return Err(ApiError::not_found());
    }
    let current = state.apps.get(&id)?;
    let mismatch = || {
        ApiError(
            StatusCode::CONFLICT,
            "Choose a newer release from the original catalog for this app.",
        )
    };
    let previous = current.catalog.ok_or_else(mismatch)?;
    if current.active.as_ref().map(|v| &v.digest) != Some(&active) {
        return Err(crate::apps::StoreError::StaleVersion.into());
    }
    let (catalog, files, release) = download(&state, &input).await?;
    let release = release.ok_or_else(mismatch)?;
    if release.feed != previous.feed
        || release.entry != previous.entry
        || release.origin != previous.origin
        || catalog.get(&input.entry).map_err(catalog_issue)?.release
            <= semver::Version::parse(&previous.release).map_err(|_| mismatch())?
    {
        return Err(mismatch());
    }
    let source = crate::apps::runtime::DeploymentInput::Catalog {
        files,
        release,
        reviewed: input.reviewed.ok_or_else(review_changed)?,
        active,
    };
    let (version, base) = state
        .runtime()?
        .stage_deployment(&id, source, &actor, None)
        .await?;
    crate::service::api::blocking(move || {
        crate::apps::web::activation(&state, &actor, &id, &version.digest, Some(base), None)
    })
    .await
}

fn review_changed() -> ApiError {
    ApiError(
        StatusCode::CONFLICT,
        "Inspect this release and confirm its exact build before installing.",
    )
}

async fn install_source(
    state: &HostState,
    runtime: &AppRuntime,
    actor: &Principal,
    id: &str,
    files: Vec<SourceFile>,
    release: Option<super::Release>,
    reviewed: Option<&str>,
) -> Reply<Version> {
    let build = runtime.catalog_build(&files).await?;
    if let Some(reviewed) = reviewed
        && build.catalog_review(id, release.as_ref())? != reviewed
    {
        return Err(review_changed());
    }
    crate::apps::web::publish_app(
        state,
        actor,
        id,
        crate::apps::web::NewApp::Source(files, build, release),
    )
    .await?
    .active
    .ok_or_else(ApiError::internal)
}

pub(crate) async fn catalog(client: &PublicHttp, feed: Option<&str>) -> Reply<Catalog> {
    let Some(feed) = feed else {
        return Catalog::bundled().map_err(catalog_issue);
    };
    if feed == super::directory::FEED {
        return super::directory::load().map_err(|_| ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "The installed catalog could not be read. Reinstall the catalog or choose another source.",
        ));
    }
    let url = super::public_feed(feed).map_err(|_| {
        ApiError(
            StatusCode::BAD_REQUEST,
            "Use a public HTTPS catalog URL without a query or credentials.",
        )
    })?;
    let bytes = fetch(
        client,
        &url,
        super::MAX_INDEX_BYTES,
        "The custom catalog is unavailable.",
    )
    .await?;
    Catalog::decode(feed, &bytes).map_err(catalog_issue)
}

async fn fetch(
    client: &PublicHttp,
    url: &Url,
    limit: usize,
    failure: &'static str,
) -> Reply<Vec<u8>> {
    let reply = client
        .get(url, url.clone(), Default::default(), limit)
        .await
        .map_err(|_| ApiError(StatusCode::BAD_GATEWAY, failure))?;
    if !reply.status.is_success() {
        return Err(ApiError(StatusCode::BAD_GATEWAY, failure));
    }
    Ok(reply.body)
}

fn catalog_issue(error: CatalogError) -> ApiError {
    match error {
        CatalogError::NotFound => ApiError(StatusCode::NOT_FOUND, "Catalog app not found."),
        CatalogError::UnsupportedCatalogVersion(_) | CatalogError::UnsupportedNativeFormat(_) => {
            ApiError(
                StatusCode::BAD_REQUEST,
                "The catalog uses an unsupported format.",
            )
        }
        _ => ApiError(
            StatusCode::BAD_REQUEST,
            "The catalog content failed validation.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        access::{Accounts, users::Users},
        service::{Profile, hosted_test_state},
    };
    use std::{path::Path, sync::Arc};

    #[tokio::test]
    #[ignore = "Requires pinned runner assets in RUNTAP_TEST_ASSETS"]
    async fn broken_catalog_source_leaves_the_app_id_available() {
        let root = tempfile::tempdir().unwrap();
        let profile = Profile::open(Some(root.path().join("profile"))).unwrap();
        let accounts = Arc::new(Accounts::open(profile.dir()).unwrap());
        let users = Arc::new(Users::open(profile.dir()).unwrap());
        let invite = users.provision_operator("Installer", 0).unwrap();
        let actor = users
            .enroll(&invite.subject, &invite.token, 0)
            .unwrap()
            .user
            .principal();
        let assets = std::env::var_os("RUNTAP_TEST_ASSETS").unwrap();
        let state = hosted_test_state(
            profile,
            accounts,
            users,
            PublicHttp::new().unwrap(),
            Some(Path::new(&assets)),
            "https://runtap.test",
        );
        let id = "unclaimed";
        let broken = vec![SourceFile {
            path: "app.ts".into(),
            bytes: b"export default ???;".to_vec(),
        }];
        let Ok(runtime) = state.runtime() else {
            panic!("test runner is unavailable");
        };
        let Err(ApiError(status, _)) =
            install_source(&state, runtime, &actor, id, broken, None, None).await
        else {
            panic!("invalid catalog source installed");
        };
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

        let mut invalid_sql = Catalog::bundled()
            .unwrap()
            .bundled_source("ledger")
            .unwrap();
        let entry = invalid_sql.iter_mut().find(|f| f.path == "app.ts").unwrap();
        let text = std::str::from_utf8(&entry.bytes)
            .unwrap()
            .replace("CREATE TABLE", "BROKEN SQL");
        assert!(text.contains("BROKEN SQL"));
        entry.bytes = text.into_bytes();
        assert!(
            install_source(&state, runtime, &actor, id, invalid_sql, None, None)
                .await
                .is_err()
        );
        assert!(!state.apps.database_path_occupied(id).unwrap());
        assert!(!state.accounts.owns_app(id, &actor).unwrap());

        let mut proposed = Install {
            feed: None,
            entry: "ledger".into(),
            id: id.into(),
            suggest_id: false,
            origin: None,
            index_digest: Some("reviewed-before-upgrade".into()),
            reviewed: None,
        };
        assert!(
            matches!(
                install(State(state.clone()), actor.clone(), Json(proposed.clone())).await,
                Err(ApiError(StatusCode::CONFLICT, _))
            ),
            "a pending bundled install cannot follow a changed catalog"
        );
        proposed.index_digest = Some(Catalog::bundled().unwrap().digest().to_owned());
        proposed.reviewed = Some("different-build".into());
        assert!(
            matches!(
                install(State(state.clone()), actor.clone(), Json(proposed.clone())).await,
                Err(ApiError(StatusCode::CONFLICT, _))
            ),
            "a reviewed install cannot accept a different binary"
        );
        assert!(!state.apps.database_path_occupied(id).unwrap());
        assert!(!state.accounts.owns_app(id, &actor).unwrap());

        let Ok(Json(installed)) = install(
            State(state),
            actor,
            Json(Install {
                feed: None,
                entry: "ledger".into(),
                id: id.into(),
                suggest_id: false,
                index_digest: None,
                reviewed: None,
                origin: None,
            }),
        )
        .await
        else {
            panic!("valid catalog source could not install under the same ID");
        };
        assert_eq!(installed["id"], id);
        assert_eq!(installed["version"]["runtime"], "workerd");
    }
}
