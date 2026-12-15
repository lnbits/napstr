// Route lookups ask the kernel which interface it would use. They send no packets.
use super::*;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::process::{Command, Stdio};

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn output(program: &Path, args: &[&str]) -> Option<String> {
    let result = Command::new(program)
        .args(args)
        .env_clear()
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    result
        .status
        .success()
        .then(|| String::from_utf8(result.stdout).ok())
        .flatten()
}

#[cfg(target_os = "linux")]
fn detect(bypass: bool) -> Option<String> {
    let ip = [
        "/usr/sbin/ip",
        "/usr/bin/ip",
        "/sbin/ip",
        "/run/current-system/sw/bin/ip",
    ]
    .iter()
    .map(Path::new)
    .find(|p| p.is_file())?;
    let route = |host| {
        let data = output(ip, &["-j", "-4", "route", "get", host])?;
        let routes: serde_json::Value = serde_json::from_str(&data).ok()?;
        Some(routes.get(0)?.get("dev")?.as_str()?.to_owned())
    };
    let dev = route("1.1.1.1")?;
    if bypass {
        return Some(dev);
    }
    if route("208.67.222.222")? != dev {
        return None;
    }
    let data = output(ip, &["-j", "-d", "link", "show", "dev", &dev])?;
    let links: serde_json::Value = serde_json::from_str(&data).ok()?;
    let link = links.get(0)?;
    let kind = link.pointer("/linkinfo/info_kind")?.as_str()?;
    let vpn = match kind {
        "wireguard" | "xfrm" | "ovpn" => true,
        "tun" => network_manager_vpn(ip, &dev).unwrap_or(false),
        _ => false,
    };
    (vpn && link["flags"].as_array()?.iter().any(|flag| flag == "UP")).then_some(dev)
}

// TUN also carries ordinary userspace traffic. Match the tunnel's address to
// an active NetworkManager VPN profile before accepting a generic TUN device.
#[cfg(target_os = "linux")]
fn network_manager_vpn(ip: &Path, dev: &str) -> Option<bool> {
    let nm = ["/usr/bin/nmcli", "/run/current-system/sw/bin/nmcli"]
        .iter()
        .map(Path::new)
        .find(|p| p.is_file())?;
    let active = output(
        nm,
        &["-t", "-f", "TYPE,UUID", "connection", "show", "--active"],
    )?;
    let addresses: serde_json::Value =
        serde_json::from_str(&output(ip, &["-j", "-4", "addr", "show", "dev", dev])?).ok()?;
    let addresses = addresses.get(0)?.get("addr_info")?.as_array()?;
    for uuid in active.lines().filter_map(|line| line.strip_prefix("vpn:")) {
        if uuid::Uuid::parse_str(uuid).is_err() {
            continue;
        }
        let Some(config) = output(
            nm,
            &[
                "-g",
                "IP4.ADDRESS",
                "connection",
                "show",
                "--active",
                "uuid",
                uuid,
            ],
        ) else {
            continue;
        };
        if config
            .lines()
            .filter_map(|a| a.split('/').next())
            .any(|ip| addresses.iter().any(|a| a["local"].as_str() == Some(ip)))
        {
            return Some(true);
        }
    }
    Some(false)
}

#[cfg(target_os = "macos")]
fn detect(bypass: bool) -> Option<String> {
    let route = |host| {
        let data = output(Path::new("/sbin/route"), &["-n", "get", "-inet", host])?;
        data.lines()
            .find_map(|line| line.trim().strip_prefix("interface: ").map(str::to_owned))
    };
    let dev = route("1.1.1.1")?;
    if bypass {
        return Some(dev);
    }
    if !dev
        .strip_prefix("utun")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        || route("208.67.222.222")? != dev
    {
        return None;
    }
    let scutil = Path::new("/usr/sbin/scutil");
    let services = output(scutil, &["--nc", "list"])?;
    for service in services.lines().filter(|line| line.contains("(Connected)")) {
        let Some(id) = service
            .split_whitespace()
            .find(|s| uuid::Uuid::parse_str(s).is_ok())
        else {
            continue;
        };
        let Some(status) = output(scutil, &["--nc", "status", id]) else {
            continue;
        };
        if status
            .lines()
            .any(|line| line.trim().strip_prefix("InterfaceName : ") == Some(dev.as_str()))
        {
            return Some(dev);
        }
    }
    None
}

#[cfg(windows)]
fn detect(bypass: bool) -> Option<String> {
    napstr_rasterbar::windows::route(false, bypass)
}
#[cfg(all(test, windows))]
pub(super) fn loopback_for_test() -> String {
    napstr_rasterbar::windows::route(true, false).expect("Windows loopback interface")
}
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn detect(bypass: bool) -> Option<String> {
    None
}

pub(super) fn interface(bypass: bool) -> Option<String> {
    use std::sync::LazyLock;
    type CachedRoute = Option<(Instant, Option<String>)>;
    static CACHE: LazyLock<[Mutex<CachedRoute>; 2]> = LazyLock::new(Default::default);
    let mut cache = CACHE[usize::from(bypass)].lock().ok()?;
    if let Some((at, dev)) = &*cache {
        if at.elapsed() < Duration::from_millis(500) {
            return dev.clone();
        }
    }
    let dev = detect(bypass);
    *cache = Some((Instant::now(), dev.clone()));
    dev
}

#[cfg(all(test, not(windows)))]
pub(super) fn loopback_for_test() -> String {
    if cfg!(target_os = "macos") {
        "lo0".into()
    } else {
        "lo".into()
    }
}
