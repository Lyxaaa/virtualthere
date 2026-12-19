//! `virtualthere doctor`: check this machine for what USB/IP needs and say what to do about
//! each problem.
//!
//! Everything is read from /proc, /sys and /etc, so it runs without root and prints "cannot tell
//! without root" where a check would need it. All paths go through [`Env::path`], which lets the
//! tests point the checks at a fake root directory.

use std::fs;
use std::path::{Path, PathBuf};

use vt_backend_usbfs::list_devices_in;

use crate::DEFAULT_PORT;

/// Xbox Wireless Adapter product ids (vendor 045e).
pub const XBOX_ADAPTER_PIDS: [u16; 3] = [0x02fe, 0x02e6, 0x02f9];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Ok,
    Info,
    Warn,
    Fail,
}

impl Level {
    fn tag(self) -> &'static str {
        match self {
            Level::Ok => "  ok  ",
            Level::Info => " info ",
            Level::Warn => " warn ",
            Level::Fail => " FAIL ",
        }
    }
}

/// One line of the report plus the advice that goes with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub level: Level,
    pub title: String,
    pub advice: Vec<String>,
}

impl Finding {
    fn new(level: Level, title: impl Into<String>) -> Self {
        Self {
            level,
            title: title.into(),
            advice: Vec::new(),
        }
    }

    fn advise(mut self, line: impl Into<String>) -> Self {
        self.advice.push(line.into());
        self
    }
}

/// Which side of USB/IP to check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Client,
    Server,
    Both,
}

impl Role {
    fn client(self) -> bool {
        matches!(self, Role::Client | Role::Both)
    }
    fn server(self) -> bool {
        matches!(self, Role::Server | Role::Both)
    }
}

/// Result of running an external command: `(exit status was 0, stdout)`.
pub type Runner = dyn Fn(&str, &[&str]) -> Option<(bool, String)>;

/// The machine being examined.
pub struct Env {
    root: PathBuf,
    euid: u32,
    /// Names of the groups the current user is in.
    groups: Vec<String>,
    kernel_release: String,
    path_dirs: Vec<PathBuf>,
    runner: Box<Runner>,
}

impl Env {
    /// The running system.
    pub fn real() -> Self {
        let root = PathBuf::from("/");
        // SAFETY: geteuid and getegid cannot fail.
        let (euid, egid) = unsafe { (libc::geteuid(), libc::getegid()) };
        let mut gids = vec![egid];
        // SAFETY: first call asks for the count, second fills a buffer of that size.
        let n = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
        if n > 0 {
            let mut buf = vec![0 as libc::gid_t; n as usize];
            let got = unsafe { libc::getgroups(n, buf.as_mut_ptr()) };
            if got >= 0 {
                buf.truncate(got as usize);
                gids.extend(buf);
            }
        }
        let group_file = fs::read_to_string("/etc/group").unwrap_or_default();
        let groups = group_file
            .lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split(':').collect();
                let gid: u32 = f.get(2)?.parse().ok()?;
                gids.contains(&gid).then(|| f[0].to_owned())
            })
            .collect();
        Self {
            root,
            euid,
            groups,
            kernel_release: fs::read_to_string("/proc/sys/kernel/osrelease")
                .map(|s| s.trim().to_owned())
                .unwrap_or_default(),
            path_dirs: std::env::var_os("PATH")
                .map(|p| std::env::split_paths(&p).collect())
                .unwrap_or_default(),
            runner: Box::new(|cmd, args| {
                let out = std::process::Command::new(cmd).args(args).output().ok()?;
                Some((
                    out.status.success(),
                    String::from_utf8_lossy(&out.stdout).into_owned(),
                ))
            }),
        }
    }

    /// An environment rooted at `root` (a fake filesystem for tests).
    pub fn fake(root: &Path, euid: u32, kernel_release: &str, runner: Box<Runner>) -> Self {
        Self {
            root: root.to_owned(),
            euid,
            groups: Vec::new(),
            kernel_release: kernel_release.to_owned(),
            path_dirs: vec![root.join("usr/bin")],
            runner,
        }
    }

    fn path(&self, abs: &str) -> PathBuf {
        self.root.join(abs.trim_start_matches('/'))
    }

    fn read(&self, abs: &str) -> Option<String> {
        fs::read_to_string(self.path(abs)).ok()
    }

    fn exists(&self, abs: &str) -> bool {
        self.path(abs).exists()
    }

    fn which(&self, name: &str) -> Option<PathBuf> {
        self.path_dirs
            .iter()
            .map(|d| d.join(name))
            .find(|p| p.is_file())
    }
}

/// What `/etc/os-release` says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Distro {
    pub id: String,
    pub id_like: Vec<String>,
    pub name: String,
}

impl Distro {
    pub fn parse(os_release: &str) -> Self {
        let mut d = Distro::default();
        for line in os_release.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let v = v.trim().trim_matches(['"', '\'']);
            match k {
                "ID" => d.id = v.to_lowercase(),
                "ID_LIKE" => d.id_like = v.split_whitespace().map(str::to_lowercase).collect(),
                "PRETTY_NAME" => d.name = v.to_owned(),
                "NAME" if d.name.is_empty() => d.name = v.to_owned(),
                _ => {}
            }
        }
        d
    }

    pub fn is_cachyos(&self) -> bool {
        self.id == "cachyos"
    }

    /// Arch, CachyOS, Manjaro, EndeavourOS and the like: `pacman` is the package manager.
    pub fn is_arch_like(&self) -> bool {
        self.id == "arch" || self.id_like.iter().any(|l| l == "arch")
    }
}

/// The CachyOS anti-cheat kernel (`7.3.9-1-cachyos-eac`) refuses modules it did not sign itself,
/// DKMS ones included.
pub fn is_eac_kernel(kernel_release: &str) -> bool {
    kernel_release.split('-').any(|p| p == "eac")
}

/// The kernel headers package for the running kernel on Arch-like systems, so that DKMS can
/// build modules: `7.3.9-1-cachyos` -> `linux-cachyos-headers`, `6.18.68-1-cachyos-lts` ->
/// `linux-cachyos-lts-headers`, `6.12.1-arch1-1` -> `linux-headers`, `6.12.1-1-lts` ->
/// `linux-lts-headers`, `6.12.1-zen1-1-zen` -> `linux-zen-headers`.
pub fn headers_package(kernel_release: &str) -> String {
    // The flavour is everything after the package release number (`-1-`, `-2-`...), or the
    // trailing word for Arch's own kernels (`-arch1-1` is the stock `linux`).
    let parts: Vec<&str> = kernel_release.split('-').collect();
    let flavour = if let Some(i) = parts
        .iter()
        .skip(1)
        .position(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    {
        parts[i + 2..].join("-")
    } else {
        String::new()
    };
    let flavour = flavour.trim();
    if flavour.is_empty() {
        "linux-headers".to_owned()
    } else {
        format!("linux-{flavour}-headers")
    }
}

fn find_file(dir: &Path, prefixes: &[&str], depth: u32) -> Option<PathBuf> {
    for e in fs::read_dir(dir).ok()?.flatten() {
        let path = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if depth > 0
                && let Some(f) = find_file(&path, prefixes, depth - 1)
            {
                return Some(f);
            }
        } else if prefixes.iter().any(|p| name.starts_with(p)) {
            return Some(path);
        }
    }
    None
}

fn find_module(env: &Env, names: &[&str]) -> Option<PathBuf> {
    let prefixes: Vec<String> = names.iter().map(|n| format!("{n}.ko")).collect();
    let prefixes: Vec<&str> = prefixes.iter().map(String::as_str).collect();
    ["/usr/lib/modules", "/lib/modules"]
        .iter()
        .find_map(|base| {
            find_file(
                &env.path(&format!("{base}/{}", env.kernel_release)),
                &prefixes,
                8,
            )
        })
}

fn module_builtin(env: &Env, file: &str) -> bool {
    ["/usr/lib/modules", "/lib/modules"].iter().any(|base| {
        env.read(&format!("{base}/{}/modules.builtin", env.kernel_release))
            .is_some_and(|t| t.lines().any(|l| l.ends_with(file)))
    })
}

fn check_os(env: &Env, distro: &Distro) -> Finding {
    let name = if distro.name.is_empty() {
        "unknown Linux"
    } else {
        &distro.name
    };
    let mut f = Finding::new(
        Level::Info,
        format!("{name}, kernel {}", env.kernel_release),
    );
    if distro.is_cachyos() {
        f = f.advise("CachyOS: kernels ship vhci-hcd, usbip-host, xpad and cdc-acm as modules.");
    }
    f
}

fn check_vhci(env: &Env, distro: &Distro) -> Vec<Finding> {
    let mut out = Vec::new();
    let platform = "/sys/devices/platform/vhci_hcd.0";
    if env.exists(platform) {
        let ports: usize = env
            .read(&format!("{platform}/status"))
            .map(|s| crate::vhci::parse_status(&s).len())
            .unwrap_or(0);
        out.push(Finding::new(
            Level::Ok,
            format!("vhci_hcd is loaded ({ports} virtual USB ports)"),
        ));
    } else if find_module(env, &["vhci-hcd", "vhci_hcd"]).is_some() {
        out.push(
            Finding::new(Level::Warn, "vhci_hcd is installed but not loaded")
                .advise("sudo modprobe vhci-hcd   (virtualthere attach/watch do this themselves when run as root)")
                .advise("To load it at every boot: echo vhci-hcd | sudo tee /etc/modules-load.d/virtualthere.conf (the package installs this file)"),
        );
    } else if module_builtin(env, "vhci-hcd.ko") {
        out.push(Finding::new(
            Level::Ok,
            "vhci_hcd is built into this kernel",
        ));
    } else {
        let mut f = Finding::new(
            Level::Fail,
            format!("this kernel ({}) has no vhci-hcd module", env.kernel_release),
        )
        .advise("The USB/IP client needs CONFIG_USBIP_VHCI_HCD. `virtualthere probe` still works without it.");
        if distro.is_cachyos() {
            f = f.advise("All linux-cachyos* kernels include it. If you just updated, reboot: the running kernel's modules were replaced on disk.");
        } else if distro.is_arch_like() {
            f = f.advise("The stock Arch `linux`, `linux-lts` and `linux-zen` kernels include it; reboot after a kernel update.");
        } else {
            f = f.advise("Install a kernel that enables USB/IP (CONFIG_USBIP_VHCI_HCD=m) or build the module.");
        }
        out.push(f);
    }
    out
}

fn check_privileges(env: &Env) -> Finding {
    if env.euid == 0 {
        Finding::new(
            Level::Ok,
            "running as root: attach, detach and watch can write vhci_hcd",
        )
    } else {
        Finding::new(Level::Info, "not running as root")
            .advise("`virtualthere attach/detach/watch` write to /sys/devices/platform/vhci_hcd.0 and need root: use sudo, or the systemd unit virtualthere-attach@.service.")
            .advise("`list`, `probe`, `doctor` and the server do not need root.")
    }
}

fn check_usbip_tool(env: &Env, distro: &Distro) -> Finding {
    match env.which("usbip") {
        Some(p) => Finding::new(
            Level::Ok,
            format!("stock usbip tool found at {} (optional)", p.display()),
        ),
        None => {
            let mut f = Finding::new(Level::Info, "stock `usbip` tool not installed (optional)")
                .advise("VirtualThere attaches devices itself; `usbip` is only handy for `usbip list -r HOST` and `usbip port`.");
            if distro.is_arch_like() {
                f = f.advise("sudo pacman -S usbip");
            }
            f
        }
    }
}

fn adapters(env: &Env) -> Vec<vt_backend_usbfs::LinuxUsbEntry> {
    list_devices_in(&env.path("/sys/bus/usb/devices"))
        .into_iter()
        .filter(|e| e.vendor_id == 0x045e && XBOX_ADAPTER_PIDS.contains(&e.product_id))
        .collect()
}

fn bound_drivers(env: &Env, busid: &str) -> Vec<String> {
    let Ok(rd) = fs::read_dir(env.path("/sys/bus/usb/devices")) else {
        return Vec::new();
    };
    let prefix = format!("{busid}:");
    let mut out = Vec::new();
    for e in rd.flatten() {
        if !e.file_name().to_string_lossy().starts_with(&prefix) {
            continue;
        }
        if let Ok(target) = fs::read_link(e.path().join("driver"))
            && let Some(name) = target.file_name()
        {
            out.push(name.to_string_lossy().into_owned());
        }
    }
    out.sort();
    out.dedup();
    out
}

fn check_xbox_adapter(env: &Env, distro: &Distro) -> Vec<Finding> {
    let found = adapters(env);
    if found.is_empty() {
        return vec![
            Finding::new(
                Level::Info,
                "no Xbox Wireless Adapter (045e:02fe/02e6/02f9) is attached right now",
            )
            .advise(
                "After `virtualthere attach`, run doctor again to check that a driver took it.",
            ),
        ];
    }
    let xone_loaded = env.exists("/sys/module/xone_dongle");
    let xone_installed = find_module(env, &["xone-dongle", "xone_dongle"]).is_some();
    let mut out = Vec::new();
    for dev in found {
        let id = format!("{:04x}:{:04x}", dev.vendor_id, dev.product_id);
        let drivers = bound_drivers(env, &dev.busid);
        if !drivers.is_empty() {
            out.push(Finding::new(
                Level::Ok,
                format!(
                    "Xbox Wireless Adapter {id} at {} is driven by {}",
                    dev.busid,
                    drivers.join(", ")
                ),
            ));
            continue;
        }
        let mut f = Finding::new(
            Level::Fail,
            format!(
                "Xbox Wireless Adapter {id} at {} has no driver bound",
                dev.busid
            ),
        )
        .advise("The in-kernel xpad driver does NOT drive this adapter; it needs the xone driver.");
        if is_eac_kernel(&env.kernel_release) && !xone_loaded {
            f = f.advise(format!(
                "This is the linux-cachyos-eac kernel ({}): it only loads modules signed by CachyOS, so a DKMS-built xone will not load. Boot another CachyOS kernel (e.g. linux-cachyos) to use the adapter.",
                env.kernel_release
            ));
        }
        if xone_loaded {
            f = f.advise("xone is loaded but did not bind: check `dmesg | grep -i xone`, and that the firmware is installed (xone-dongle-firmware).");
            if !firmware_present(env) {
                f = f.advise("No xone_dongle_*.bin firmware found in /usr/lib/firmware: install xone-dongle-firmware (or run xone-get-firmware.sh).");
            }
        } else if xone_installed {
            f = f.advise("xone is installed but not loaded: sudo modprobe xone-dongle, then replug the adapter on the server (or detach and attach again).");
        } else if distro.is_cachyos() {
            let headers = headers_package(&env.kernel_release);
            f = f.advise(format!(
                "On CachyOS:  sudo pacman -S xone-dkms xone-dongle-firmware {headers}"
            ));
            f = f.advise("Then: sudo modprobe xone-dongle, and detach/attach the adapter again.");
        } else if distro.is_arch_like() {
            let headers = headers_package(&env.kernel_release);
            f = f.advise(format!(
                "On Arch: install {headers} and the AUR packages xone-dkms and xone-dongle-firmware, then sudo modprobe xone-dongle and detach/attach the adapter again."
            ));
        } else {
            f = f.advise("Install the xone kernel driver (and the adapter firmware) for this kernel from your distribution's packages or the xone project, then detach/attach again.");
        }
        out.push(f);
    }
    out
}

fn firmware_present(env: &Env) -> bool {
    ["/usr/lib/firmware", "/lib/firmware"]
        .iter()
        .any(|d| find_file(&env.path(d), &["xone_dongle_"], 0).is_some())
}

fn check_udev_access(env: &Env) -> Vec<Finding> {
    let mut out = Vec::new();
    let rule = [
        "/usr/lib/udev/rules.d/70-virtualthere.rules",
        "/lib/udev/rules.d/70-virtualthere.rules",
        "/etc/udev/rules.d/70-virtualthere.rules",
    ]
    .into_iter()
    .find(|p| env.exists(p));
    out.push(match rule {
        Some(p) => Finding::new(Level::Ok, format!("udev rule installed ({p})")),
        None => Finding::new(Level::Info, "no VirtualThere udev rule installed")
            .advise("Without it only root can export real devices. The Arch package installs /usr/lib/udev/rules.d/70-virtualthere.rules; otherwise copy packaging/linux/udev/70-virtualthere.rules and run: sudo udevadm control --reload"),
    });
    let group = env
        .read("/etc/group")
        .is_some_and(|g| g.lines().any(|l| l.starts_with("virtualthere:")));
    if group {
        let member = env.groups.iter().any(|g| g == "virtualthere");
        out.push(if member || env.euid == 0 {
            Finding::new(Level::Ok, "group `virtualthere` exists and you have access to it")
        } else {
            Finding::new(Level::Info, "group `virtualthere` exists; you are not in it")
                .advise("A desktop login gets access through TAG+=\"uaccess\"; for ssh sessions or scripts: sudo usermod -aG virtualthere $USER, then log in again.")
        });
    } else {
        out.push(Finding::new(Level::Info, "no `virtualthere` group").advise(
            "The package creates it (sysusers.d). By hand: sudo groupadd --system virtualthere",
        ));
    }
    out
}

/// Is something listening on TCP `port`? `None` when /proc/net is unreadable.
fn listening(env: &Env, port: u16) -> Option<bool> {
    let mut any = false;
    let mut found = false;
    for f in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let Some(text) = env.read(f) else { continue };
        any = true;
        for line in text.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() > 3
                && cols[3] == "0A"
                && cols[1]
                    .rsplit_once(':')
                    .and_then(|(_, p)| u16::from_str_radix(p, 16).ok())
                    == Some(port)
            {
                found = true;
            }
        }
    }
    any.then_some(found)
}

fn check_firewall(env: &Env) -> Vec<Finding> {
    let mut out = Vec::new();
    match listening(env, DEFAULT_PORT) {
        Some(true) => out.push(Finding::new(
            Level::Ok,
            format!("something is listening on TCP {DEFAULT_PORT} (the server is running)"),
        )),
        Some(false) => out.push(
            Finding::new(Level::Info, format!("nothing is listening on TCP {DEFAULT_PORT}"))
                .advise("Start the server: sudo systemctl enable --now virtualthere-server (config in /etc/virtualthere/server.conf), or run virtualthere-server by hand."),
        ),
        None => {}
    }

    let mut any_firewall = false;
    // ufw
    let ufw_on = env.read("/etc/ufw/ufw.conf").is_some_and(|c| {
        c.lines()
            .any(|l| l.trim().eq_ignore_ascii_case("ENABLED=yes"))
    });
    if ufw_on {
        any_firewall = true;
        let rules = ["/etc/ufw/user.rules", "/etc/ufw/user6.rules"]
            .iter()
            .filter_map(|p| env.read(p))
            .collect::<Vec<_>>();
        if rules.is_empty() {
            out.push(
                Finding::new(Level::Info, "ufw is active; its rules need root to read")
                    .advise(format!("sudo ufw status | grep -E '{DEFAULT_PORT}|virtualthere'"))
                    .advise("To open it for your LAN only: sudo ufw allow from 192.168.1.0/24 to any app VirtualThere   (profile from the package; the name is case-sensitive)"),
            );
        } else if rules.iter().any(|r| ufw_rules_open(r)) {
            out.push(Finding::new(
                Level::Ok,
                format!("ufw is active and allows TCP {DEFAULT_PORT}"),
            ));
        } else {
            out.push(
                Finding::new(Level::Warn, format!("ufw is active and does not allow TCP {DEFAULT_PORT}"))
                    .advise("For your LAN only: sudo ufw allow from 192.168.1.0/24 to any app VirtualThere   (profile from the package; the name is case-sensitive)")
                    .advise("CachyOS enables ufw with incoming connections denied by default, so the server role needs this rule."),
            );
        }
    }
    // firewalld
    let fw_on = env.exists("/run/firewalld.pid")
        || (env.runner)("systemctl", &["is-active", "firewalld"])
            .is_some_and(|(ok, out)| ok && out.trim() == "active");
    if fw_on {
        any_firewall = true;
        let open =
            |args: &[&str]| (env.runner)("firewall-cmd", args).map(|(_, out)| out.trim() == "yes");
        let by_service = open(&["--query-service=virtualthere"]);
        let by_port = open(&["--query-port=3240/tcp"]);
        let advice = "sudo firewall-cmd --permanent --add-service=virtualthere && sudo firewall-cmd --reload   (service file from the package; or --add-port=3240/tcp)";
        out.push(match (by_service, by_port) {
            (Some(true), _) | (_, Some(true)) => {
                Finding::new(Level::Ok, format!("firewalld is running and allows TCP {DEFAULT_PORT}"))
            }
            (None, None) => Finding::new(Level::Info, "firewalld is running; could not query it")
                .advise(format!("sudo firewall-cmd --list-all   and make sure TCP {DEFAULT_PORT} (service virtualthere) is open"))
                .advise(advice),
            _ => Finding::new(
                Level::Warn,
                format!("firewalld is running and TCP {DEFAULT_PORT} is not open in the default zone"),
            )
            .advise(advice),
        });
    }
    if !any_firewall {
        out.push(Finding::new(
            Level::Info,
            "no active ufw or firewalld found (nftables/iptables rules are not checked)",
        ));
    }
    out
}

fn ufw_rules_open(rules: &str) -> bool {
    rules.lines().any(|l| {
        l.starts_with("### tuple ###")
            && l.contains(" allow ")
            && (l.split_whitespace().any(|w| w == "3240") || l.contains("virtualthere"))
    })
}

/// Run every check for `role`.
pub fn run(env: &Env, role: Role) -> Vec<Finding> {
    let distro = Distro::parse(&env.read("/etc/os-release").unwrap_or_default());
    let mut out = vec![check_os(env, &distro)];
    if role.client() {
        out.extend(check_vhci(env, &distro));
        out.push(check_privileges(env));
        out.push(check_usbip_tool(env, &distro));
        out.extend(check_xbox_adapter(env, &distro));
    }
    if role.server() {
        out.extend(check_udev_access(env));
        out.extend(check_firewall(env));
    }
    out
}

/// Check that a server answers (the optional `-r HOST` part of doctor).
pub fn remote_finding(remote: &str, result: Result<usize, String>) -> Finding {
    let addr = crate::normalize_remote(remote);
    match result {
        Ok(n) => Finding::new(
            Level::Ok,
            format!("server {addr} answers and exports {n} device(s)"),
        ),
        Err(e) => Finding::new(Level::Fail, format!("cannot reach server {addr}: {e}"))
            .advise("Is virtualthere-server (or the Android app) running? Is TCP 3240 open on the server's firewall? Same network?"),
    }
}

/// Plain-text report.
pub fn render(findings: &[Finding]) -> String {
    let mut s = String::new();
    for f in findings {
        s += &format!("[{}] {}\n", f.level.tag(), f.title);
        for a in &f.advice {
            s += &format!("         {a}\n");
        }
    }
    let fails = findings.iter().filter(|f| f.level == Level::Fail).count();
    let warns = findings.iter().filter(|f| f.level == Level::Warn).count();
    s += &format!("\n{fails} problem(s), {warns} warning(s)\n");
    s
}

pub fn has_failures(findings: &[Finding]) -> bool {
    findings.iter().any(|f| f.level == Level::Fail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("vt-doctor-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn put(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    fn no_commands() -> Box<Runner> {
        Box::new(|_, _| None)
    }

    const CACHY: &str =
        "NAME=\"CachyOS Linux\"\nPRETTY_NAME=\"CachyOS\"\nID=cachyos\nID_LIKE=arch\n";

    /// A usb device directory like sysfs has it, with one interface.
    fn usb_device(root: &Path, busid: &str, pid: &str, driver: Option<&str>) {
        let dev = root.join("sys/bus/usb/devices").join(busid);
        fs::create_dir_all(&dev).unwrap();
        for (n, v) in [
            ("busnum", "1"),
            ("devnum", "7"),
            ("idVendor", "045e"),
            ("idProduct", pid),
            ("bDeviceClass", "ff"),
        ] {
            put(&dev, n, v);
        }
        let itf = root
            .join("sys/bus/usb/devices")
            .join(format!("{busid}:1.0"));
        fs::create_dir_all(&itf).unwrap();
        if let Some(d) = driver {
            let drv = root.join("sys/bus/usb/drivers").join(d);
            fs::create_dir_all(&drv).unwrap();
            symlink(&drv, itf.join("driver")).unwrap();
        }
    }

    #[test]
    fn distro_and_headers() {
        let d = Distro::parse(CACHY);
        assert!(d.is_cachyos() && d.is_arch_like());
        assert_eq!(d.name, "CachyOS");
        assert!(!Distro::parse("ID=debian\n").is_arch_like());
        assert!(Distro::parse("ID=endeavouros\nID_LIKE=arch\n").is_arch_like());
        assert_eq!(headers_package("7.3.9-1-cachyos"), "linux-cachyos-headers");
        assert_eq!(
            headers_package("6.18.68-1-cachyos-lts"),
            "linux-cachyos-lts-headers"
        );
        assert_eq!(
            headers_package("7.3.9-2-cachyos-bore"),
            "linux-cachyos-bore-headers"
        );
        assert_eq!(headers_package("6.12.1-arch1-1"), "linux-headers");
        assert_eq!(headers_package("6.12.1-1-lts"), "linux-lts-headers");
        assert_eq!(headers_package("6.12.1-zen1-1-zen"), "linux-zen-headers");
        assert!(is_eac_kernel("7.3.9-1-cachyos-eac"));
        assert!(!is_eac_kernel("7.3.9-1-cachyos"));
        assert!(!is_eac_kernel("7.3.9-1-cachyos-bore"));
        assert_eq!(headers_package("garbage"), "linux-headers");
    }

    #[test]
    fn xbox_adapter_without_driver_on_cachyos_needs_xone() {
        let root = tmp("xone");
        put(&root, "etc/os-release", CACHY);
        usb_device(&root, "1-1", "02fe", None);
        let env = Env::fake(&root, 1000, "7.3.9-1-cachyos", no_commands());
        let findings = run(&env, Role::Client);
        let f = findings
            .iter()
            .find(|f| f.level == Level::Fail && f.title.contains("045e:02fe"))
            .expect("failing adapter finding");
        let text = f.advice.join("\n");
        assert!(text.contains("xpad driver does NOT drive"), "{text}");
        assert!(
            text.contains("sudo pacman -S xone-dkms xone-dongle-firmware linux-cachyos-headers"),
            "{text}"
        );
        assert!(has_failures(&findings));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn xbox_adapter_with_driver_is_ok_and_other_distros_get_generic_advice() {
        let root = tmp("bound");
        put(&root, "etc/os-release", CACHY);
        usb_device(&root, "1-1", "02fe", Some("xone-dongle"));
        let env = Env::fake(&root, 1000, "7.3.9-1-cachyos", no_commands());
        let findings = run(&env, Role::Client);
        assert!(
            findings
                .iter()
                .any(|f| f.level == Level::Ok && f.title.contains("driven by xone-dongle")),
            "{findings:?}"
        );
        fs::remove_dir_all(&root).unwrap();

        let root = tmp("debian");
        put(
            &root,
            "etc/os-release",
            "ID=debian\nPRETTY_NAME=\"Debian GNU/Linux 13\"\n",
        );
        usb_device(&root, "1-1", "02e6", None);
        let env = Env::fake(&root, 0, "6.12.0-amd64", no_commands());
        let findings = run(&env, Role::Client);
        let f = findings
            .iter()
            .find(|f| f.level == Level::Fail && f.title.contains("02e6"))
            .unwrap();
        let text = f.advice.join("\n");
        assert!(!text.contains("pacman"), "{text}");
        assert!(text.contains("xone"));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn xone_installed_but_not_loaded() {
        let root = tmp("xone-installed");
        put(&root, "etc/os-release", CACHY);
        usb_device(&root, "1-1", "02fe", None);
        put(
            &root,
            "usr/lib/modules/7.3.9-1-cachyos/updates/dkms/xone-dongle.ko.zst",
            "",
        );
        let env = Env::fake(&root, 1000, "7.3.9-1-cachyos", no_commands());
        let f = run(&env, Role::Client)
            .into_iter()
            .find(|f| f.level == Level::Fail && f.title.contains("045e"))
            .unwrap();
        assert!(f.advice.join("\n").contains("modprobe xone-dongle"));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn vhci_states() {
        let root = tmp("vhci");
        put(&root, "etc/os-release", CACHY);
        let rel = "7.3.9-1-cachyos";
        let env = Env::fake(&root, 1000, rel, no_commands());
        // neither loaded nor installed
        let f = check_vhci(&env, &Distro::parse(CACHY));
        assert_eq!(f[0].level, Level::Fail);
        // installed (zstd compressed, as on CachyOS)
        put(
            &root,
            &format!("usr/lib/modules/{rel}/kernel/drivers/usb/usbip/vhci-hcd.ko.zst"),
            "",
        );
        let f = check_vhci(&env, &Distro::parse(CACHY));
        assert_eq!(f[0].level, Level::Warn);
        assert!(f[0].advice.join(" ").contains("modprobe vhci-hcd"));
        // loaded
        put(
            &root,
            "sys/devices/platform/vhci_hcd.0/status",
            "hub port sta spd dev      sockfd local_busid\nhs  0000 004 000 00000000 000000 0-0\nss  0008 004 000 00000000 000000 0-0\n",
        );
        let f = check_vhci(&env, &Distro::parse(CACHY));
        assert_eq!(f[0].level, Level::Ok);
        assert!(f[0].title.contains("2 virtual USB ports"), "{}", f[0].title);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn builtin_vhci_counts() {
        let root = tmp("builtin");
        let rel = "6.1.0-test";
        put(
            &root,
            &format!("usr/lib/modules/{rel}/modules.builtin"),
            "kernel/drivers/usb/usbip/vhci-hcd.ko\n",
        );
        let env = Env::fake(&root, 1000, rel, no_commands());
        assert_eq!(check_vhci(&env, &Distro::default())[0].level, Level::Ok);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn ufw_states() {
        let root = tmp("ufw");
        put(
            &root,
            "etc/ufw/ufw.conf",
            "# comment\nENABLED=yes\nLOGLEVEL=low\n",
        );
        let env = Env::fake(&root, 1000, "x", no_commands());
        // rules unreadable (no user.rules in the fake tree): cannot tell
        let f = check_firewall(&env);
        assert!(
            f.iter()
                .any(|f| f.level == Level::Info && f.title.contains("ufw is active"))
        );
        // rules present but closed
        put(
            &root,
            "etc/ufw/user.rules",
            "### tuple ### allow tcp 22 0.0.0.0/0 any 0.0.0.0/0 in\n",
        );
        let f = check_firewall(&env);
        let w = f.iter().find(|f| f.level == Level::Warn).expect("warn");
        assert!(w.advice.join(" ").contains("to any app VirtualThere"));
        // open
        put(
            &root,
            "etc/ufw/user.rules",
            "### tuple ### allow tcp 3240 0.0.0.0/0 any 0.0.0.0/0 in\n",
        );
        let f = check_firewall(&env);
        assert!(
            f.iter()
                .any(|f| f.level == Level::Ok && f.title.contains("ufw"))
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn firewalld_states_and_listener() {
        let root = tmp("firewalld");
        put(&root, "run/firewalld.pid", "123\n");
        put(
            &root,
            "proc/net/tcp",
            "  sl  local_address rem_address   st\n   0: 00000000:0CA8 00000000:0000 0A 00000000:00000000\n",
        );
        let closed: Box<Runner> = Box::new(|cmd, args| {
            assert_eq!(cmd, "firewall-cmd");
            let _ = args;
            Some((false, "no\n".into()))
        });
        let env = Env::fake(&root, 1000, "x", closed);
        let f = check_firewall(&env);
        assert!(
            f.iter()
                .any(|f| f.level == Level::Ok && f.title.contains("listening on TCP 3240"))
        );
        assert!(
            f.iter()
                .any(|f| f.level == Level::Warn && f.title.contains("firewalld"))
        );
        let open: Box<Runner> = Box::new(|_, args| {
            Some((
                true,
                if args[0].contains("service") {
                    "yes\n"
                } else {
                    "no\n"
                }
                .into(),
            ))
        });
        let env = Env::fake(&root, 1000, "x", open);
        assert!(
            check_firewall(&env)
                .iter()
                .any(|f| f.level == Level::Ok && f.title.contains("firewalld"))
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn no_firewall_and_empty_machine_degrade_gracefully() {
        let root = tmp("empty");
        let env = Env::fake(&root, 1000, "", no_commands());
        let findings = run(&env, Role::Both);
        assert!(!findings.is_empty());
        let text = render(&findings);
        assert!(text.contains("problem(s)"), "{text}");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn udev_rule_and_group_checks() {
        let root = tmp("udev");
        let env = Env::fake(&root, 1000, "x", no_commands());
        let f = check_udev_access(&env);
        assert!(f.iter().all(|f| f.level == Level::Info));
        put(&root, "usr/lib/udev/rules.d/70-virtualthere.rules", "");
        put(&root, "etc/group", "virtualthere:x:970:\n");
        let f = check_udev_access(&env);
        assert!(f[0].level == Level::Ok);
        assert!(f[1].title.contains("not in it"));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn render_lists_advice() {
        let f = vec![
            Finding::new(Level::Fail, "broken").advise("fix it"),
            Finding::new(Level::Ok, "fine"),
        ];
        let t = render(&f);
        assert!(t.contains("FAIL ] broken") && t.contains("fix it") && t.contains("1 problem(s)"));
        assert_eq!(
            remote_finding("h", Err("refused".into())).level,
            Level::Fail
        );
        assert_eq!(remote_finding("h", Ok(2)).level, Level::Ok);
    }
}
