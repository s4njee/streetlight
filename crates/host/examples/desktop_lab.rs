//! Real host on alternate ports for an isolated macOS viewer smoke run.
//! Run with scratch XDG config and an isolated Wayland/PipeWire session.
use std::io::BufRead;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use streetlight_host::{
    config::{App, Compositor, Settings},
    media::MediaServer,
    server,
};
use streetlight_proto::media::{MediaHeader, StreamKind};
use streetlight_proto::{control::MDNS_SERVICE, net::Identity};
use tokio::net::UdpSocket;

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let control: u16 = args
        .next()
        .context("usage: desktop_lab CONTROL_PORT MEDIA_PORT")?
        .parse()?;
    let media: u16 = args.next().context("media port required")?.parse()?;
    ensure!(
        control >= 1024 && media >= 1024 && control != media,
        "use distinct test ports"
    );
    let web = std::env::var("STREETLIGHT_LAB_WEB_PORT")
        .ok()
        .map(|port| port.parse::<u16>())
        .transpose()?;
    ensure!(
        web.is_none_or(|port| port >= 1024 && port != control && port != media),
        "use a separate test management port"
    );
    let config = PathBuf::from(
        std::env::var_os("XDG_CONFIG_HOME").context("scratch XDG_CONFIG_HOME required")?,
    );
    ensure!(
        config.is_absolute() && config.is_dir(),
        "set an existing absolute scratch XDG_CONFIG_HOME"
    );
    tracing_subscriber::fmt().with_env_filter("info").init();
    let apps = std::env::var("STREETLIGHT_LAB_PROBE_COMMAND")
        .ok()
        .map(|command| App {
            id: "mac-input-probe".into(),
            name: "Isolated input probe".into(),
            command: Some(command),
            stop_on_disconnect: true,
            compositor: Compositor::Gamescope,
            gamescope_args: vec![],
        })
        .into_iter()
        .collect();
    let settings = Settings {
        host_name: format!("Streetlight desktop lab {control}"),
        apps,
        ..Settings::load()
    };
    let identity = Identity::load_or_create(&config.join("streetlight"), "host")?;
    let loss = std::env::var("STREETLIGHT_LAB_LOSS_PORT")
        .ok()
        .map(|port| -> Result<_> {
            let port: u16 = port.parse()?;
            ensure!(
                port >= 1024 && port != control && port != media && Some(port) != web,
                "use a distinct UDP port for the lossy lab relay"
            );
            let viewer: Ipv4Addr = std::env::var("STREETLIGHT_LAB_LOSS_VIEWER_IP")
                .context("the loss relay needs the disposable viewer Mac's LAN IPv4 address")?
                .parse()?;
            Ok((port, viewer))
        })
        .transpose()?;
    let bound_media = media;
    let mut media = MediaServer::bind(bound_media)?;
    if let Some((port, _)) = loss {
        media.port = port;
    }
    let state = if args.next().as_deref() == Some("--portal") {
        let support = streetlight_host::capture::portal::Support::probe().await?;
        println!("Portal control available: {}", support.keyboard_mouse);
        server::AppState::new_portal(identity, settings, media, support)
    } else {
        server::AppState::new(identity, settings, media)
    };
    let mdns = mdns_sd::ServiceDaemon::new()?;
    let discovery = mdns_sd::ServiceInfo::new(
        MDNS_SERVICE,
        &format!("Streetlight desktop lab {control}"),
        &format!("streetlight-lab-{control}.local."),
        "",
        control,
        None,
    )?
    .enable_addr_auto();
    mdns.register(discovery)?;
    read_approvals(state.clone());
    tokio::select! {
        r = server::run(state.clone(), control) => r,
        r = async { match web {
            Some(port) => streetlight_host::web::run(state, port).await,
            None => std::future::pending().await,
        }} => r,
        r = async { match loss {
            Some((port, viewer)) => relay_loss(port, bound_media, viewer).await,
            None => std::future::pending().await,
        }} => r,
        _ = tokio::signal::ctrl_c() => Ok(()),
    }
}

/// Only used by this isolated lab. Impair encrypted video datagrams between
/// its own media socket and one specified viewer machine, leaving control alone.
async fn relay_loss(port: u16, media: u16, viewer: Ipv4Addr) -> Result<()> {
    let front = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)).await?;
    let back = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    back.connect((Ipv4Addr::LOCALHOST, media)).await?;
    let mut to_host = [0; 2048];
    let mut to_viewer = [0; 2048];
    let mut peer = None;
    let mut data = 0u64;
    let mut dropped = 0u64;
    tracing::info!("lab media loss relay ready on UDP {port}");
    loop {
        tokio::select! {
            packet = front.recv_from(&mut to_host) => {
                let (n, source) = packet?;
                if source.ip() == std::net::IpAddr::V4(viewer)
                    && MediaHeader::read(&to_host[..n]).is_some_and(|h| h.stream == StreamKind::Probe)
                {
                    peer = Some(source);
                    back.send(&to_host[..n]).await?;
                }
            }
            packet = back.recv(&mut to_viewer) => {
                let n = packet?;
                let Some(peer) = peer else { continue };
                if MediaHeader::read(&to_viewer[..n])
                    .is_some_and(|h| h.stream == StreamKind::Video && h.shard_index < h.data_shards)
                {
                    data += 1;
                    if data % 40 == 0 {
                        dropped += 1;
                        if dropped == 1 || dropped % 64 == 0 {
                            tracing::info!("lab loss: dropped {dropped} video data packets");
                        }
                        continue;
                    }
                }
                front.send_to(&to_viewer[..n], peer).await?;
            }
        }
    }
}

fn read_approvals(state: Arc<server::AppState>) {
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            let line = line.trim();
            if line == "status" {
                println!(
                    "{}",
                    serde_json::to_string(&*state.status.lock().unwrap()).unwrap()
                );
            } else if line.len() == 4 && line.bytes().all(|b| b.is_ascii_digit()) {
                println!(
                    "{}",
                    if state.submit_pin(line.into()) {
                        "PIN submitted"
                    } else {
                        "No pairing is waiting"
                    }
                );
            }
        }
    });
}
