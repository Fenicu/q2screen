//! Network status and Wi-Fi control.
//!
//! On the printer, wpa_supplicant runs for wlan0 with a control socket in /run/wpa_supplicant
//! (group netdev) and dhcpcd assigns addresses; NetworkManager is off. We speak the control
//! socket protocol directly, as `wpa_cli` and QIDI's screen do.

use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::link::{OnUpdate, Update};

fn wlan() -> String {
    std::env::var("Q2SCREEN_WIFI").unwrap_or_else(|_| "wlan0".into())
}
fn ethernet() -> String {
    std::env::var("Q2SCREEN_ETH").unwrap_or_else(|_| "eth0".into())
}
const WPA_DIR: &str = "/run/wpa_supplicant";

#[derive(Debug, Clone, Default)]
pub struct Iface {
    pub present: bool,
    pub up: bool,
    pub ip: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WifiNet {
    pub ssid: String,
    /// dBm; -100 when the network is saved but not seen in the last scan.
    pub signal: i32,
    pub secured: bool,
    pub saved: bool,
    pub current: bool,
}

#[derive(Debug, Clone, Default)]
pub struct NetInfo {
    pub available: bool,
    /// Why the page can't manage the network (development PC), or a wpa_supplicant problem.
    pub reason: String,
    pub eth: Iface,
    pub wifi: Iface,
    pub ssid: String,
    pub signal: Option<i32>,
    pub scanning: bool,
    pub networks: Vec<WifiNet>,
}

#[derive(Debug, Clone)]
pub enum NetCommand {
    Refresh,
    Scan,
    /// Empty psk: use the saved network with this SSID, or connect to an open one.
    Connect {
        ssid: String,
        psk: String,
    },
    Forget(String),
}

pub enum NetMode {
    Local,
    Mock,
    Unavailable(String),
}

pub type NetSender = mpsc::Sender<NetCommand>;

pub fn spawn(mode: NetMode, on_update: OnUpdate) -> NetSender {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("net".into())
        .spawn(move || match mode {
            NetMode::Local => Local { on_update, scan: Vec::new(), scanning: false }.run(rx),
            NetMode::Mock => crate::mock::net_loop(rx, on_update),
            NetMode::Unavailable(reason) => {
                on_update(Update::Net(NetInfo { available: false, reason, ..Default::default() }));
                for _ in rx {}
            }
        })
        .expect("spawn net thread");
    tx
}

struct Local {
    on_update: OnUpdate,
    /// Last scan: (ssid, dBm, secured)
    scan: Vec<(String, i32, bool)>,
    scanning: bool,
}

impl Local {
    fn run(mut self, rx: mpsc::Receiver<NetCommand>) {
        self.publish();
        loop {
            match rx.recv_timeout(Duration::from_secs(15)) {
                Ok(NetCommand::Refresh) | Err(mpsc::RecvTimeoutError::Timeout) => self.publish(),
                Ok(NetCommand::Scan) => self.scan(),
                Ok(NetCommand::Connect { ssid, psk }) => self.connect(&ssid, &psk),
                Ok(NetCommand::Forget(ssid)) => self.forget(&ssid),
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn toast(&self, text: impl Into<String>) {
        (self.on_update)(Update::Toast(text.into()));
    }

    fn publish(&self) {
        (self.on_update)(Update::Net(self.info()));
    }

    fn info(&self) -> NetInfo {
        let mut info = NetInfo { available: true, scanning: self.scanning, ..Default::default() };
        info.eth = iface(&ethernet());
        info.wifi = iface(&wlan());
        let mut saved = Vec::new();
        match Wpa::open(&wlan()) {
            Ok(w) => {
                if let Ok(st) = w.cmd("STATUS")
                    && kv(&st, "wpa_state").as_deref() == Some("COMPLETED")
                {
                    info.ssid = kv(&st, "ssid").map(|s| unescape(&s)).unwrap_or_default();
                }
                if !info.ssid.is_empty() {
                    info.signal = w.cmd("SIGNAL_POLL").ok().and_then(|s| kv(&s, "RSSI")).and_then(|v| v.parse().ok());
                }
                if let Ok(list) = w.cmd("LIST_NETWORKS") {
                    saved = parse_list(&list).into_iter().map(|(_, ssid)| ssid).collect();
                }
            }
            Err(e) => info.reason = format!("wpa_supplicant: {e}"),
        }

        let mut nets: Vec<WifiNet> = self
            .scan
            .iter()
            .map(|(ssid, signal, secured)| WifiNet {
                ssid: ssid.clone(),
                signal: *signal,
                secured: *secured,
                saved: saved.contains(ssid),
                current: *ssid == info.ssid,
            })
            .collect();
        for s in &saved {
            if !nets.iter().any(|n| &n.ssid == s) {
                let current = *s == info.ssid;
                nets.push(WifiNet {
                    ssid: s.clone(),
                    signal: if current { info.signal.unwrap_or(-100) } else { -100 },
                    secured: true,
                    saved: true,
                    current,
                });
            }
        }
        nets.sort_by(|a, b| b.current.cmp(&a.current).then(b.signal.cmp(&a.signal)));
        info.networks = nets;
        info
    }

    fn scan(&mut self) {
        self.scanning = true;
        self.publish();
        let result = (|| -> Result<Vec<(String, i32, bool)>, String> {
            let w = Wpa::open(&wlan()).map_err(|e| e.to_string())?;
            let r = w.cmd("SCAN").map_err(|e| e.to_string())?;
            if r.trim() != "OK" && !r.contains("FAIL-BUSY") {
                return Err(r.trim().to_string());
            }
            std::thread::sleep(Duration::from_secs(4));
            let out = w.cmd("SCAN_RESULTS").map_err(|e| e.to_string())?;
            Ok(parse_scan(&out))
        })();
        self.scanning = false;
        match result {
            Ok(list) => self.scan = list,
            Err(e) => self.toast(format!("Поиск сетей: {e}")),
        }
        self.publish();
    }

    fn connect(&mut self, ssid: &str, psk: &str) {
        self.toast(format!("Подключение к «{ssid}»…"));
        let result = (|| -> Result<bool, String> {
            let w = Wpa::open(&wlan()).map_err(|e| e.to_string())?;
            let list = w.cmd("LIST_NETWORKS").map_err(|e| e.to_string())?;
            let existing = parse_list(&list).into_iter().find(|(_, s)| s == ssid).map(|(id, _)| id);
            let (id, created) = match existing {
                Some(id) if psk.is_empty() => (id, false),
                _ => {
                    if let Some(old) = existing {
                        w.ok(&format!("REMOVE_NETWORK {old}"))?;
                    }
                    let id = w.cmd("ADD_NETWORK").map_err(|e| e.to_string())?.trim().to_string();
                    if id.parse::<u32>().is_err() {
                        return Err(format!("ADD_NETWORK: {id}"));
                    }
                    w.ok(&format!("SET_NETWORK {id} ssid {}", hex(ssid)))?;
                    if psk.is_empty() {
                        w.ok(&format!("SET_NETWORK {id} key_mgmt NONE"))?;
                    } else {
                        w.ok(&format!("SET_NETWORK {id} psk \"{psk}\""))?;
                    }
                    (id, true)
                }
            };
            w.ok(&format!("SELECT_NETWORK {id}"))?;
            let deadline = Instant::now() + Duration::from_secs(25);
            let mut connected = false;
            while Instant::now() < deadline {
                std::thread::sleep(Duration::from_secs(1));
                if let Ok(st) = w.cmd("STATUS") {
                    let ok = kv(&st, "wpa_state").as_deref() == Some("COMPLETED");
                    if ok && kv(&st, "ssid").map(|s| unescape(&s)).as_deref() == Some(ssid) {
                        connected = true;
                        break;
                    }
                }
            }
            // SELECT_NETWORK disabled the others; let wpa_supplicant fall back to them again.
            let _ = w.cmd("ENABLE_NETWORK all");
            if connected {
                let _ = w.cmd("SAVE_CONFIG");
            } else {
                if created {
                    let _ = w.cmd(&format!("REMOVE_NETWORK {id}"));
                }
                let _ = w.cmd("RECONNECT");
            }
            Ok(connected)
        })();
        match result {
            Ok(true) => self.toast(format!("Подключено к «{ssid}»")),
            Ok(false) => self.toast(format!("Не удалось подключиться к «{ssid}», проверьте пароль")),
            Err(e) => self.toast(format!("Wi-Fi: {e}")),
        }
        self.publish();
    }

    fn forget(&mut self, ssid: &str) {
        let result = (|| -> Result<(), String> {
            let w = Wpa::open(&wlan()).map_err(|e| e.to_string())?;
            let list = w.cmd("LIST_NETWORKS").map_err(|e| e.to_string())?;
            for (id, s) in parse_list(&list) {
                if s == ssid {
                    w.ok(&format!("REMOVE_NETWORK {id}"))?;
                }
            }
            w.ok("SAVE_CONFIG")
        })();
        match result {
            Ok(()) => self.toast(format!("Сеть «{ssid}» забыта")),
            Err(e) => self.toast(format!("Wi-Fi: {e}")),
        }
        self.publish();
    }
}

/// One request/reply exchange per call over wpa_supplicant's control socket.
struct Wpa {
    sock: UnixDatagram,
    local: PathBuf,
}

impl Wpa {
    fn open(iface: &str) -> std::io::Result<Self> {
        static N: AtomicU32 = AtomicU32::new(0);
        let local =
            PathBuf::from(format!("/tmp/q2screen-wpa-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_file(&local);
        let w = Self { sock: UnixDatagram::bind(&local)?, local };
        w.sock.connect(format!("{WPA_DIR}/{iface}"))?;
        w.sock.set_read_timeout(Some(Duration::from_secs(5)))?;
        Ok(w)
    }

    fn cmd(&self, c: &str) -> std::io::Result<String> {
        self.sock.send(c.as_bytes())?;
        let mut buf = vec![0u8; 32 * 1024];
        loop {
            let n = self.sock.recv(&mut buf)?;
            let s = String::from_utf8_lossy(&buf[..n]).into_owned();
            // Unsolicited events start with "<level>"; we never ATTACH, but skip them anyway.
            if !s.starts_with('<') {
                return Ok(s);
            }
        }
    }

    /// A command that must answer OK. The error names only the command, never its arguments
    /// (they can contain the password).
    fn ok(&self, c: &str) -> Result<(), String> {
        let name = c.split(' ').next().unwrap_or(c);
        let r = self.cmd(c).map_err(|e| format!("{name}: {e}"))?;
        if r.trim() == "OK" { Ok(()) } else { Err(format!("{name}: {}", r.trim())) }
    }
}

impl Drop for Wpa {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.local);
    }
}

fn iface(name: &str) -> Iface {
    let dir = PathBuf::from("/sys/class/net").join(name);
    if !dir.exists() {
        return Iface::default();
    }
    let carrier = std::fs::read_to_string(dir.join("carrier")).map(|s| s.trim() == "1").unwrap_or(false);
    Iface { present: true, up: carrier, ip: if carrier { ipv4(name) } else { None } }
}

/// First IPv4 address of an interface, from `ip -j -4 addr`.
fn ipv4(name: &str) -> Option<String> {
    let out = std::process::Command::new("ip").args(["-j", "-4", "addr", "show", "dev", name]).output().ok()?;
    let v: Value = serde_json::from_slice(&out.stdout).ok()?;
    v.get(0)?.get("addr_info")?.as_array()?.iter().find_map(|a| a.get("local")?.as_str().map(str::to_string))
}

fn kv(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=').map(str::to_string))
}

/// `LIST_NETWORKS`: "network id / ssid / bssid / flags" then tab-separated rows.
fn parse_list(text: &str) -> Vec<(String, String)> {
    text.lines()
        .skip(1)
        .filter_map(|l| {
            let mut f = l.split('\t');
            Some((f.next()?.to_string(), unescape(f.next()?)))
        })
        .collect()
}

/// `SCAN_RESULTS`: "bssid / frequency / signal level / flags / ssid"; keep the strongest per SSID.
fn parse_scan(text: &str) -> Vec<(String, i32, bool)> {
    let mut out: Vec<(String, i32, bool)> = Vec::new();
    for l in text.lines().skip(1) {
        let f: Vec<&str> = l.split('\t').collect();
        if f.len() < 5 {
            continue;
        }
        let ssid = unescape(f[4]);
        if ssid.is_empty() {
            continue;
        }
        let signal = f[2].parse().unwrap_or(-100);
        let secured = ["WPA", "RSN", "WEP", "SAE"].iter().any(|k| f[3].contains(k));
        match out.iter_mut().find(|(s, _, _)| *s == ssid) {
            Some(e) if e.1 < signal => *e = (ssid, signal, secured),
            Some(_) => {}
            None => out.push((ssid, signal, secured)),
        }
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.1));
    out
}

/// wpa_supplicant prints SSIDs with C-style escapes (\xNN for non-ASCII bytes).
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            match b[i + 1] {
                b'x' if i + 3 < b.len() => {
                    if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 2..i + 4]).unwrap_or(""), 16) {
                        out.push(v);
                        i += 4;
                        continue;
                    }
                    out.push(b'\\');
                    i += 1;
                    continue;
                }
                b'n' => out.push(b'\n'),
                b'r' => out.push(b'\r'),
                b't' => out.push(b'\t'),
                b'e' => out.push(0x1b),
                c => out.push(c),
            }
            i += 2;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// SSID as hex: works for any characters, no quoting rules.
fn hex(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unescapes_cyrillic_ssid() {
        // "Дом" in UTF-8
        assert_eq!(unescape("\\xd0\\x94\\xd0\\xbe\\xd0\\xbc"), "Дом");
        assert_eq!(unescape("a\\\\b\\\"c"), "a\\b\"c");
        assert_eq!(unescape("plain"), "plain");
    }

    #[test]
    fn parses_scan_results() {
        let text = "bssid / frequency / signal level / flags / ssid\n\
            aa:bb\t2412\t-60\t[WPA2-PSK-CCMP][ESS]\tHome\n\
            cc:dd\t5180\t-50\t[WPA2-PSK-CCMP][ESS]\tHome\n\
            ee:ff\t2437\t-70\t[ESS]\tGuest\n\
            11:22\t2437\t-80\t[WPA2-PSK-CCMP][ESS]\t\n";
        let r = parse_scan(text);
        assert_eq!(r, vec![("Home".into(), -50, true), ("Guest".into(), -70, false)]);
    }
}
