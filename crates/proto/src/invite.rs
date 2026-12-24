//! A link that pairs a viewer without a PIN (TRUST-2). The host shows it as a QR code; a viewer
//! takes it wherever it takes an address:
//!   streetlight://pair?f=<fingerprint>&s=<secret>&a=<address>&a=…&n=<name>
//! The secret has 128 bits, works once, and only for a few minutes. The fingerprint pins the host
//! before anything is said to it, so nobody in between learns or uses the secret.
use std::fmt::Write as _;

pub const SCHEME: &str = "streetlight://pair?";
/// The most a viewer reads; a QR code holds less.
const MAX_LINK: usize = 2048;
const MAX_ADDRESSES: usize = 6;

#[derive(Clone, PartialEq, Eq)]
pub struct Invitation {
    /// The host's certificate, as [`crate::pair::fingerprint_hex`]
    pub fingerprint: String,
    pub secret: String,
    /// Where it may answer, the likeliest first, each with its port
    pub addresses: Vec<String>,
    /// What the host calls itself, for the person to read
    pub name: String,
}

/// Without the secret, so it stays out of logs.
impl std::fmt::Debug for Invitation {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { write!(f, "Invitation to {:?} at {:?}", self.name, self.addresses) }
}

pub fn random_secret() -> String { hex(&rand::random::<[u8; 16]>()) }

fn hex(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }

fn is_hex(text: &str, len: usize) -> bool { text.len() == len && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) }

pub fn is_link(text: &str) -> bool { text.trim_start().get(..12).is_some_and(|start| start.eq_ignore_ascii_case("streetlight:")) }

impl Invitation {
    pub fn link(&self) -> String {
        let mut link = format!("{SCHEME}f={}&s={}", self.fingerprint, self.secret);
        for address in self.addresses.iter().take(MAX_ADDRESSES) { write!(link, "&a={}", escape(address)).unwrap(); }
        write!(link, "&n={}", escape(&self.name.chars().take(40).collect::<String>())).unwrap();
        link
    }

    /// None for anything but a whole invitation.
    pub fn parse(link: &str) -> Option<Self> {
        let link = link.trim();
        if link.len() > MAX_LINK { return None; }
        let query = link.strip_prefix(SCHEME)?;
        let (mut fingerprint, mut secret, mut addresses, mut name) = (String::new(), String::new(), Vec::new(), String::new());
        for part in query.split('&') {
            let (key, value) = part.split_once('=')?;
            let value = unescape(value)?;
            match key {
                "f" => fingerprint = value,
                "s" => secret = value,
                "a" if addresses.len() < MAX_ADDRESSES => addresses.push(value),
                "n" => name = value.chars().filter(|c| !c.is_control()).take(40).collect(),
                _ => {}
            }
        }
        let address = |a: &String| !a.is_empty() && a.len() <= 255 && a.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:[]%_".contains(&b));
        (is_hex(&fingerprint, 64) && is_hex(&secret, 32) && !addresses.is_empty() && addresses.iter().all(address))
            .then_some(Self { fingerprint, secret, addresses, name })
    }
}

fn escape(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~:[]".contains(&b) { out.push(b.into()); } else { write!(out, "%{b:02X}").unwrap(); }
    }
    out
}

fn unescape(text: &str) -> Option<String> {
    let (mut bytes, mut out) = (text.bytes(), Vec::new());
    while let Some(b) = bytes.next() {
        out.push(if b == b'%' {
            let digits = [bytes.next()?, bytes.next()?];
            u8::from_str_radix(std::str::from_utf8(&digits).ok()?, 16).ok()?
        } else { b });
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_is_read_back_and_anything_else_refused() {
        let invitation = Invitation { fingerprint: "ab".repeat(32), secret: random_secret(), addresses: vec!["192.168.1.20:47800".into(), "[fd7a::1]:47800".into()], name: "Büro & Co = 1".into() };
        let link = invitation.link();
        assert!(link.is_ascii() && is_link(&link));
        assert_eq!(Invitation::parse(&format!(" {link}\n")), Some(invitation.clone()));
        assert!(!format!("{invitation:?}").contains(&invitation.secret));
        for bad in ["", "192.168.1.20", "streetlight://pair?", &link.replace("s=", "x="), &link.replace("a=", "b="), &link.replace("f=ab", "f=zz"),
            &link.replace("192.168.1.20", "a%2Fb"), &link.replace("n=", "n=%F"), &link.repeat(12)] {
            assert_eq!(Invitation::parse(bad), None, "{bad}");
        }
    }
}
