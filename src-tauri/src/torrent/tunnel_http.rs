use super::*;
#[cfg(windows)]
#[path = "windows_http.rs"]
mod windows_http;
fn tls_config() -> Result<rustls::ClientConfig> {
    // Supplying the trust store avoids granting the worker access to the OS keychain.
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(tls)
}
#[cfg(not(windows))]
async fn get(
    dev: &str,
    _bypass: bool,
    url: &reqwest::Url,
    ips: &[std::net::Ipv4Addr],
    accept: &str,
    cap: usize,
) -> Result<Vec<u8>> {
    let tls = tls_config()?;
    let builder = reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8));
    let host = url.host_str().context("Missing hostname")?;
    let ips: Vec<_> = ips.iter().map(|ip| SocketAddr::from((*ip, 0))).collect();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let builder = builder.interface(dev);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    anyhow::bail!("VPN interface binding is unavailable");
    let mut response = builder
        .resolve_to_addrs(host, &ips)
        .build()?
        .get(url.clone())
        .header("accept", accept)
        .send()
        .await?
        .error_for_status()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            chunk.len() <= cap - bytes.len(),
            "Torrent response too large"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
#[cfg(windows)]
use windows_http::get;
// Resolve through the same tunnel as the subsequent connection. An OS resolver
// can have a different route and could disclose a custom search hostname.
async fn addresses(dev: &str, bypass: bool, host: &str) -> Result<Vec<std::net::Ipv4Addr>> {
    if let Ok(ip) = host.parse() {
        return Ok(vec![ip]);
    }
    let mut url = reqwest::Url::parse("https://1.1.1.1/dns-query")?;
    url.query_pairs_mut()
        .append_pair("name", host)
        .append_pair("type", "A");
    let body = get(
        dev,
        bypass,
        &url,
        &[std::net::Ipv4Addr::new(1, 1, 1, 1)],
        "application/dns-json",
        64 * 1024,
    )
    .await?;
    let answer: serde_json::Value = serde_json::from_slice(&body)?;
    let ips: Vec<_> = answer["Answer"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v["type"] == 1)
        .filter_map(|v| v["data"].as_str()?.parse().ok())
        .collect();
    ensure!(
        !ips.is_empty(),
        "Torrent DNS lookup returned no IPv4 addresses"
    );
    Ok(ips)
}

pub(super) async fn http(
    dev: &str,
    bypass: bool,
    url: &reqwest::Url,
    cap: usize,
) -> Result<Vec<u8>> {
    let ips = addresses(
        dev,
        bypass,
        url.host_str().context("Missing search hostname")?,
    )
    .await?;
    get(dev, bypass, url, &ips, "application/json", cap).await
}
pub(super) async fn bootstrap(dev: &str, bypass: bool) -> Result<Vec<String>> {
    let mut peers = Vec::new();
    for (host, port) in [
        ("dht.transmissionbt.com", 6881),
        ("dht.libtorrent.org", 25401),
    ] {
        if let Ok(ips) = addresses(dev, bypass, host).await {
            peers.extend(ips.into_iter().map(|ip| format!("{ip}:{port}")));
        }
    }
    ensure!(
        !peers.is_empty(),
        "Cannot resolve torrent bootstrap peers on the selected network interface"
    );
    Ok(peers)
}
