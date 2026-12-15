// reqwest's interface option is Unix-only. Bind before connecting so the first
// packet, including the DNS-over-HTTPS request, already uses IP_UNICAST_IF.
use super::*;
use http_body_util::{BodyExt, Empty};
use hyper_util::rt::TokioIo;
use std::os::windows::io::AsRawSocket;
use tokio::io::{AsyncRead, AsyncWrite};
trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

pub(super) async fn get(
    dev: &str,
    bypass: bool,
    url: &reqwest::Url,
    ips: &[std::net::Ipv4Addr],
    accept: &str,
    cap: usize,
) -> Result<Vec<u8>> {
    tokio::time::timeout(Duration::from_secs(8), async {
        let port = url.port_or_known_default().context("Missing port")?;
        let host = url.host_str().context("Missing host")?;
        let mut connected = None;
        for ip in ips {
            let socket = tokio::net::TcpSocket::new_v4()?;
            napstr_rasterbar::windows::bind(socket.as_raw_socket() as usize, dev, bypass)?;
            if let Ok(stream) = socket.connect(SocketAddr::from((*ip, port))).await {
                connected = Some(stream);
                break;
            }
        }
        let tcp = connected.context("Could not connect on the selected network interface")?;
        let stream: Box<dyn Stream> = if url.scheme() == "https" {
            let tls = tokio_rustls::TlsConnector::from(Arc::new(tls_config()?));
            Box::new(
                tls.connect(
                    rustls::pki_types::ServerName::try_from(host.to_owned())?,
                    tcp,
                )
                .await?,
            )
        } else {
            Box::new(tcp)
        };
        let (mut sender, conn) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(conn);
        let uri = &url[url::Position::BeforePath..];
        let authority = &url[url::Position::BeforeHost..url::Position::AfterPort];
        let req = hyper::Request::builder()
            .uri(uri)
            .header("host", authority)
            .header("accept", accept)
            .body(Empty::<bytes::Bytes>::new())?;
        let res = sender.send_request(req).await?;
        ensure!(
            res.status().is_success(),
            "Torrent HTTP request failed ({})",
            res.status()
        );
        let mut body = res.into_body();
        let mut bytes = Vec::new();
        while let Some(frame) = body.frame().await {
            if let Ok(data) = frame?.into_data() {
                ensure!(
                    data.len() <= cap - bytes.len(),
                    "Torrent response too large"
                );
                bytes.extend_from_slice(&data);
            }
        }
        Ok(bytes)
    })
    .await?
}
