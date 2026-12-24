//! Which side to update when the host and the viewer differ (SHIP-3).
use std::cmp::Ordering;

pub const VIEWER: &str = env!("CARGO_PKG_VERSION");

/// The parts that decide what a side can do. A patch release adds nothing the other has to know.
fn release(version: &str) -> Option<(u32, u32)> {
    let mut parts = version.trim_start_matches('v').split(['.', '-', '+']).map(|part| part.parse().ok());
    Some((parts.next()??, parts.next()??))
}

/// Both versions in one line, and which side is behind.
pub fn line(host: &str) -> String { compare(host, VIEWER) }

fn compare(host: &str, viewer: &str) -> String {
    // The host chooses this text.
    let host: String = host.chars().filter(|c| c.is_ascii_alphanumeric() || ".-+".contains(*c)).take(24).collect();
    let advice = match release(&host).zip(release(viewer)).map(|(host, viewer)| host.cmp(&viewer)) {
        Some(Ordering::Less) => ". Update the host to use everything this viewer can do",
        Some(Ordering::Greater) => ". Update this viewer to use everything the host can do",
        _ => "",
    };
    format!("Host {host}, viewer {viewer}{advice}")
}

/// What to say when the two have no protocol in common.
pub const INCOMPATIBLE: &str = "this viewer and the host are too far apart in age to talk to each other. Update Streetlight on both";

/// TLS alert 120: no common application protocol
pub fn incompatible(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| matches!(cause.downcast_ref::<quinn::ConnectionError>(),
        Some(quinn::ConnectionError::TransportError(e)) if e.code == quinn::TransportErrorCode::crypto(120))
        || matches!(cause.downcast_ref::<quinn::ConnectionError>(),
        Some(quinn::ConnectionError::ConnectionClosed(e)) if e.error_code == quinn::TransportErrorCode::crypto(120)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_side_that_is_behind() {
        assert_eq!(compare("0.1.0", "0.1.0"), "Host 0.1.0, viewer 0.1.0");
        assert_eq!(compare("0.1.9", "0.1.0"), "Host 0.1.9, viewer 0.1.0");
        assert!(compare("0.9.0", "0.10.0").contains("Update the host"));
        assert!(compare("1.0.0-beta", "0.10.0").contains("Update this viewer"));
        assert_eq!(compare("<b>?</b>\n", "0.1.0"), "Host bb, viewer 0.1.0");
    }

    #[test]
    fn a_host_of_another_age_is_explained() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let identity = streetlight_proto::net::Identity::load_or_create(dir.path(), "host").unwrap();
            // A host that speaks only what no viewer has yet
            let mut tls = rustls::ServerConfig::builder_with_provider(std::sync::Arc::new(rustls::crypto::ring::default_provider()))
                .with_protocol_versions(&[&rustls::version::TLS13]).unwrap().with_no_client_auth()
                .with_single_cert(vec![identity.cert.clone()], identity.key.clone_key().into()).unwrap();
            tls.alpn_protocols = vec![b"streetlight/99".to_vec()];
            let config = quinn::ServerConfig::with_crypto(std::sync::Arc::new(quinn::crypto::rustls::QuicServerConfig::try_from(tls).unwrap()));
            let host = quinn::Endpoint::server(config, "127.0.0.1:0".parse().unwrap()).unwrap();
            let address = host.local_addr().unwrap();
            tokio::spawn(async move { while let Some(incoming) = host.accept().await { let _ = incoming.await; } });
            let mut viewer = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
            viewer.set_default_client_config(streetlight_proto::net::desktop_client_config(&identity).unwrap());
            let error = viewer.connect(address, "streetlight").unwrap().await.unwrap_err();
            assert!(incompatible(&error.into()));
        });
    }
}
