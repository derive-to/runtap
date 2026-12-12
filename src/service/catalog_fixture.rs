use super::*;
use std::env;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires a local HTTPS catalog and provider fixture"]
async fn serve() -> Result<()> {
    let dir = tempfile::Builder::new()
        .prefix("rt-cat-")
        .tempdir_in("/tmp")?;
    let profile = Profile::open(Some(dir.path().join("profile")))?;
    let address = (
        [127, 0, 0, 1],
        env::var("RUNTAP_FIXTURE_PORT")?.parse::<u16>()?,
    )
        .into();
    let ca = reqwest::Certificate::from_pem(&std::fs::read(env::var("RUNTAP_FIXTURE_CA")?)?)?;
    let names = env::var("RUNTAP_FIXTURE_HOSTS")?;
    let http = crate::net::PublicHttp::fixture_with_hosts(
        address,
        ca,
        &names.split(',').collect::<Vec<_>>(),
    );
    let bind = SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, 0);
    tokio::select! {
        result = serve_instance(profile,bind,None,Router::new(),http) => result,
        _ = tokio::task::spawn_blocking(|| std::io::stdin().read_line(&mut String::new())) => Ok(()),
    }
}
