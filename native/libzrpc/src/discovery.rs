//! LAN device discovery (UDP broadcast, port 5577).
//!
//! Recovered protocol (REPORT Phase 0, mac `discover_session::boardcast` ->
//! `discover_utils::make_discover_request` -> `make_cipher_key` + `aes::encrypt`
//! -> `udp_socket::broadcast`):
//!   request  = AES-256-GCM( JSON {"key":"tdxnassearch"} )            (raw bytes)
//!   response = AES-256-GCM( JSON {id/nas_id, ip, hostname, ...} )    (raw bytes)
//!   key/iv   = MT19937(4728423) derivation (same as JS service-config).
//!
//! Verified against a real Z2Pro (2026-12-02): the request must be sent as the
//! **raw ciphertext**, not hex — a hex string is silently ignored by the NAS.
//! The NAS answers from its own address on port 5577, which is enough to learn
//! its LAN IP; the reply body is encrypted with a device-side key we cannot
//! reproduce, so responders whose payload does not decrypt are still recorded
//! (with an empty `nas_id`) so `start_service` can fall back to the source IP.

use std::net::UdpSocket;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::crypto;

pub const DISCOVERY_PORT: u16 = 5577;
pub const DISCOVERY_MAGIC: &str = "tdxnassearch";

/// Cache of discovered devices so start_service can resolve nas_id -> ip.
static CACHE: OnceLock<Mutex<Vec<Device>>> = OnceLock::new();

fn cache() -> &'static Mutex<Vec<Device>> {
    CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

pub fn remember(devices: &[Device]) {
    let mut c = cache().lock().unwrap();
    for d in devices {
        // Anonymous responders (payload not decodable) have no nas_id — key
        // those by address so repeated broadcasts do not pile up.
        let dup = if d.nas_id.is_empty() {
            c.iter().any(|x| x.ip == d.ip)
        } else {
            c.iter().any(|x| x.nas_id == d.nas_id)
        };
        if !dup {
            c.push(d.clone());
        }
    }
}

/// Pick a LAN candidate for `nas_id`: an exact identity match when the reply
/// could be decrypted, otherwise the single anonymous responder.
///
/// The NAS answers discovery from the address its LAN interface uses, so the
/// source IP is the connection target. When several anonymous devices answer we
/// cannot tell which one is ours and return `None` (the caller keeps the relay
/// tunnel rather than proxying to a stranger's NAS). A nas_id that already looks
/// like an IP (IP-direct login) is returned as-is.
pub fn candidate_ip(nas_id: &str) -> Option<String> {
    candidate_in(&cache().lock().unwrap(), nas_id)
}

fn candidate_in(devices: &[Device], nas_id: &str) -> Option<String> {
    if nas_id.contains('.') || nas_id.contains(':') {
        return Some(nas_id.to_string());
    }
    if let Some(d) = devices
        .iter()
        .find(|d| d.nas_id == nas_id && !d.ip.is_empty())
    {
        return Some(d.ip.clone());
    }
    let mut anonymous = devices
        .iter()
        .filter(|d| d.nas_id.is_empty() && !d.ip.is_empty());
    let first = anonymous.next()?;
    if anonymous.next().is_some() {
        return None;
    }
    Some(first.ip.clone())
}

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub nas_id: String,
    pub ip: String,
    pub hostname: String,
    pub port: u16,
}

/// Build the AES-256-GCM discovery request. The wire carries the raw
/// ciphertext (tag appended); a hex-encoded body is ignored by the real NAS.
pub fn make_request() -> Vec<u8> {
    let key = crypto::derive_key_js();
    let payload = json!({ "key": DISCOVERY_MAGIC }).to_string();
    crypto::encrypt_gcm(&key, payload.as_bytes())
}

/// Parse a discovery datagram. Accepts raw ciphertext (what real hardware
/// sends) and, for compatibility with earlier notes, a hex-encoded body.
pub fn parse_response(payload: &[u8]) -> Option<Device> {
    let key = crypto::derive_key_js();
    let ct = match hex::decode(String::from_utf8_lossy(payload).trim()) {
        Ok(v) => v,
        Err(_) => payload.to_vec(),
    };
    let pt = crypto::decrypt_gcm(&key, &ct).ok()?;
    let v: Value = serde_json::from_slice(&pt).ok()?;
    let nas_id = v
        .get("nas_id")
        .or_else(|| v.get("id"))
        .and_then(|x| x.as_str())?
        .to_string();
    let ip = v.get("ip").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let hostname = v
        .get("hostname")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let port = v.get("port").and_then(|x| x.as_u64()).unwrap_or(5055) as u16;
    Some(Device { nas_id, ip, hostname, port })
}

/// Encode a Device into an encrypted response (used by tests / mock NAS).
pub fn make_response(d: &Device) -> Vec<u8> {
    let key = crypto::derive_key_js();
    let payload = json!({
        "key": DISCOVERY_MAGIC,
        "nas_id": d.nas_id,
        "id": d.nas_id,
        "ip": d.ip,
        "hostname": d.hostname,
        "port": d.port,
    })
    .to_string();
    crypto::encrypt_gcm(&key, payload.as_bytes())
}

/// Broadcast a discovery request and collect responses until `timeout`.
///
/// A responder whose payload does not decrypt is still recorded with its source
/// address (empty nas_id): the NAS answers from the LAN address we need, and the
/// body is encrypted with a key we cannot derive.
pub fn discover(timeout: Duration) -> std::io::Result<Vec<Device>> {
    let sock = UdpSocket::bind("0.0.0.0:0")?;
    sock.set_broadcast(true)?;
    sock.set_read_timeout(Some(Duration::from_millis(200)))?;
    let req = make_request();
    sock.send_to(&req, ("255.255.255.255", DISCOVERY_PORT))?;

    let mut devices: Vec<Device> = Vec::new();
    let deadline = Instant::now() + timeout;
    let mut buf = [0u8; 65535];
    while Instant::now() < deadline {
        match sock.recv_from(&mut buf) {
            Ok((n, addr)) => {
                let mut d = parse_response(&buf[..n]).unwrap_or_else(|| Device {
                    nas_id: String::new(),
                    ip: addr.ip().to_string(),
                    hostname: String::new(),
                    port: 5055,
                });
                if d.ip.is_empty() {
                    d.ip = addr.ip().to_string();
                }
                let dup = if d.nas_id.is_empty() {
                    devices.iter().any(|x| x.ip == d.ip)
                } else {
                    devices.iter().any(|x| x.nas_id == d.nas_id)
                };
                if !dup {
                    devices.push(d);
                }
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(ref e) if e.kind() == std::io::ErrorKind::TimedOut => continue,
            Err(_) => break,
        }
    }
    remember(&devices);
    Ok(devices)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_roundtrip() {
        let req = make_request();
        // The wire body is the raw ciphertext; decrypting it must yield the magic JSON.
        let pt = crypto::decrypt_gcm(&crypto::derive_key_js(), &req).unwrap();
        let v: Value = serde_json::from_slice(&pt).unwrap();
        assert_eq!(v["key"], DISCOVERY_MAGIC);
    }

    #[test]
    fn response_parse() {
        let d = Device {
            nas_id: "Z04A123456".into(),
            ip: "192.168.1.50".into(),
            hostname: "zspace-nas".into(),
            port: 5055,
        };
        let wire = make_response(&d);
        let parsed = parse_response(&wire).expect("parse");
        assert_eq!(parsed, d);
    }

    #[test]
    fn response_parse_accepts_hex_body() {
        let d = Device {
            nas_id: "Z04A123456".into(),
            ip: "192.168.1.50".into(),
            hostname: "zspace-nas".into(),
            port: 5055,
        };
        let hexed = hex::encode(make_response(&d));
        assert_eq!(parse_response(hexed.as_bytes()).expect("parse"), d);
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_response(b"not-hex").is_none());
        assert!(parse_response(&[0x00, 0x11, 0x22, 0x33]).is_none());
    }

    #[test]
    fn candidate_prefers_identity_then_single_anonymous() {
        let devices = [
            Device {
                nas_id: "N1".into(),
                ip: "10.0.0.1".into(),
                hostname: String::new(),
                port: 5055,
            },
            Device {
                nas_id: String::new(),
                ip: "10.0.0.2".into(),
                hostname: String::new(),
                port: 5055,
            },
        ];
        assert_eq!(candidate_in(&devices, "N1").as_deref(), Some("10.0.0.1"));
        assert_eq!(candidate_in(&devices, "NULL").as_deref(), Some("10.0.0.2"));
        // An IP-shaped nas_id (IP-direct login) is used verbatim.
        assert_eq!(candidate_in(&devices, "192.168.1.9").as_deref(), Some("192.168.1.9"));
        // Several anonymous responders are ambiguous -> keep the relay tunnel.
        let two = [
            devices[1].clone(),
            Device {
                nas_id: String::new(),
                ip: "10.0.0.3".into(),
                hostname: String::new(),
                port: 5055,
            },
        ];
        assert_eq!(candidate_in(&two, "NULL"), None);
    }
}
