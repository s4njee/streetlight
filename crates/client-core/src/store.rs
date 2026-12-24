//! Hosts this client has paired with (pinned certificate fingerprints).

use std::path::Path;

use serde::{Deserialize, Serialize};
use streetlight_proto::control::{AppInfo, HostRoute, WakeTarget};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnownHost {
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub certificate_der: Vec<u8>,
    pub name: String,
    pub last_addr: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub preferred_addr: Option<String>,
    #[serde(default)]
    pub last_used: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wake_targets: Vec<WakeTarget>,
    /// Every address it says it can be reached at (REACH-2)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routes: Vec<HostRoute>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub apps: Vec<AppInfo>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn editing_a_route_preserves_the_pin_and_signed_in_updates_keep_the_alias() {
        let mut known: KnownHosts = serde_json::from_str(r#"{"hosts":[{"fingerprint":"fp","name":"Mac","last_addr":"10.0.0.1:47800"}]}"#).unwrap();
        assert!(known.edit("fp", "Studio", "studio.local:48970"));
        assert!(!known.edit("fp", "bad", "host name"));
        known.insert("fp".into(), "Mac".into(), "10.0.0.8:48970".into());
        let saved = known.get("fp").unwrap();
        assert_eq!(saved.display_name.as_deref(), Some("Studio"));
        assert_eq!(saved.preferred_addr.as_deref(), Some("studio.local:48970"));
        assert_eq!(saved.last_addr, "10.0.0.8:48970");
        assert!(saved.last_used > 0);
    }

    #[test]
    fn a_vpn_that_is_off_is_not_forgotten() {
        let mut known = KnownHosts::default();
        known.insert("fp".into(), "PC".into(), "10.0.0.8:47800".into());
        let route = |address: &str, vpn| HostRoute { address: address.parse().unwrap(), vpn };
        assert!(known.set_routes("fp", vec![route("10.0.0.8", false), route("100.64.0.8", true)]));
        assert!(!known.set_routes("fp", vec![route("10.0.0.8", false)]), "nothing new");
        assert!(!known.set_routes("fp", vec![]));
        assert!(known.set_routes("fp", vec![route("10.0.0.9", false)]));
        assert_eq!(known.get("fp").unwrap().routes, [route("10.0.0.9", false), route("100.64.0.8", true)]);
        assert!(known.set_routes("fp", vec![route("10.0.0.9", false), route("100.64.0.9", true)]));
        assert_eq!(known.get("fp").unwrap().routes.len(), 2);
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KnownHosts {
    pub hosts: Vec<KnownHost>,
}

impl KnownHosts {
    pub fn load(dir: &Path) -> Self {
        std::fs::read(dir.join("hosts.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        write_private(dir, "hosts.json", &serde_json::to_vec_pretty(self)?)
    }

    pub fn get(&self, fp: &str) -> Option<&KnownHost> {
        self.hosts.iter().find(|h| h.fingerprint == fp)
    }

    pub fn insert(&mut self, fingerprint: String, name: String, last_addr: String) {
        self.remember(fingerprint, name, last_addr, None);
    }

    pub(crate) fn insert_with_certificate(&mut self, certificate_der: Vec<u8>, name: String, last_addr: String) {
        let fingerprint = streetlight_proto::pair::fingerprint_hex(&streetlight_proto::pair::fingerprint(&certificate_der));
        self.remember(fingerprint, name, last_addr, Some(certificate_der));
    }

    fn remember(&mut self, fingerprint: String, name: String, last_addr: String, certificate_der: Option<Vec<u8>>) {
        let old = self.get(&fingerprint).cloned();
        self.hosts.retain(|h| h.fingerprint != fingerprint);
        let last_used = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
        self.hosts.push(match old {
            Some(old) => KnownHost { name, last_addr, last_used, certificate_der: certificate_der.unwrap_or(old.certificate_der), ..old },
            None => KnownHost { fingerprint, name, last_addr, last_used, certificate_der: certificate_der.unwrap_or_default(),
                display_name: None, preferred_addr: None, wake_targets: Vec::new(), routes: Vec::new(), apps: Vec::new() },
        });
    }

    pub fn edit(&mut self, fp: &str, name: &str, endpoint: &str) -> bool {
        let (name, endpoint) = (name.trim(), endpoint.trim());
        if name.len() > 80 || endpoint.len() > 255 || name.chars().any(char::is_control)
            || endpoint.chars().any(|c| c.is_control() || c.is_whitespace()) { return false; }
        let Some(host) = self.hosts.iter_mut().find(|h| h.fingerprint == fp) else { return false; };
        host.display_name = (!name.is_empty()).then(|| name.into());
        host.preferred_addr = (!endpoint.is_empty()).then(|| endpoint.into());
        true
    }

    /// Whether that changed anything. A host that names none now keeps what it said before.
    pub(crate) fn set_wake_targets(&mut self, fp: &str, targets: Vec<WakeTarget>) -> bool {
        let Some(host) = self.hosts.iter_mut().find(|h| h.fingerprint == fp) else { return false };
        if targets.is_empty() || host.wake_targets == targets { return false; }
        host.wake_targets = targets;
        true
    }

    /// Whether that changed anything. A VPN that is off for now keeps its address: a host that
    /// names only its own network's doesn't take away how to reach it from elsewhere.
    pub(crate) fn set_routes(&mut self, fp: &str, mut routes: Vec<HostRoute>) -> bool {
        let Some(host) = self.hosts.iter_mut().find(|h| h.fingerprint == fp) else { return false };
        if routes.is_empty() { return false; }
        if !routes.iter().any(|route| route.vpn) { routes.extend(host.routes.iter().filter(|route| route.vpn)); }
        routes.truncate(streetlight_proto::routes::MAX_ROUTES);
        if host.routes == routes { return false; }
        host.routes = routes;
        true
    }

    pub fn remove(&mut self, fp: &str) {
        self.hosts.retain(|h| h.fingerprint != fp);
    }
}

/// Replaces a file whole, for this user alone to read.
pub(crate) fn write_private(dir: &Path, name: &str, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    std::fs::create_dir_all(dir)?;
    let temporary = dir.join(format!(".{name}-{:016x}.next", rand::random::<u64>()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary)?;
    let result = file.write_all(data).and_then(|()| file.sync_all()).and_then(|()| std::fs::rename(&temporary, dir.join(name)));
    if result.is_err() { let _ = std::fs::remove_file(temporary); }
    result
}
