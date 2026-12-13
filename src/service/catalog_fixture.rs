use super::*;
use std::env;

#[test]
#[ignore = "Requires a local HTTPS catalog and provider fixture"]
fn serve() -> Result<()> {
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
    run_daemon(&profile, async {
        let (closed, stop) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            let _ = std::io::stdin().read_line(&mut String::new());
            let _ = closed.send(());
        });
        tokio::select! {
            result = serve_instance(profile.clone(), bind, None, http) => result,
            _ = stop => Ok(()),
        }
    })
}
