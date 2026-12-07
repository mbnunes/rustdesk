use hbb_common::ResultType;
// Kept in hbb_common because `config::patch()` needs the shell lookup; re-exported
// here so the long-standing `platform::linux::CMD_SH` paths are unchanged.
#[cfg(target_os = "linux")]
pub use hbb_common::sh::{run_cmds_trim_newline, CMD_LOGINCTL, CMD_PS, CMD_SH};
#[cfg(target_os = "freebsd")]
pub use users;
#[cfg(target_os = "freebsd")]
pub use x11;
#[cfg(target_os = "freebsd")]
lazy_static::lazy_static! {
    pub static ref CMD_LOGINCTL: String = find_cmd_path("loginctl");
    pub static ref CMD_PS: String = find_cmd_path("ps");
    pub static ref CMD_SH: String = find_cmd_path("sh");
}
#[cfg(target_os = "freebsd")]
fn find_cmd_path(cmd: &'static str) -> String {
    for prefix in ["/bin", "/usr/bin", "/usr/local/bin"] {
        let test_cmd = format!("{}/{}", prefix, cmd);
        if Path::new(&test_cmd).exists() {
            return test_cmd;
        }
    }
    if let Ok(output) = Command::new("which").arg(cmd).output() {
        if output.status.success() {
            return String::from_utf8_lossy(&output.stdout).trim().to_string();
        }
    }
    cmd.to_string()
}
#[cfg(target_os = "freebsd")]
pub fn run_cmds_trim_newline(cmds: &str) -> ResultType<String> {
    let output = Command::new(CMD_SH.as_str()).args(["-c", cmds]).output()?;
    let out = String::from_utf8_lossy(&output.stdout);
    Ok(if out.ends_with('\n') {
        out[..out.len() - 1].to_string()
    } else {
        out.to_string()
    })
}
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Command,
};
use users::{get_current_uid, get_user_by_uid, os::unix::UserExt};

use sctk::{
    output::OutputData,
    output::{OutputHandler, OutputState},
    reexports::client::protocol::wl_output::WlOutput,
    reexports::client::{globals, Proxy},
    reexports::client::{Connection, QueueHandle},
    registry::{ProvidesRegistryState, RegistryState},
};

lazy_static::lazy_static! {
    pub static ref DISTRO: Distro = Distro::new();
}

pub const DISPLAY_SERVER_WAYLAND: &str = "wayland";
pub const DISPLAY_SERVER_X11: &str = "x11";
pub const DISPLAY_DESKTOP_KDE: &str = "KDE";

pub const XDG_CURRENT_DESKTOP: &str = "XDG_CURRENT_DESKTOP";

pub struct Distro {
    pub name: String,
    pub version_id: String,
}

impl Distro {
    fn new() -> Self {
        let name = run_cmds("awk -F'=' '/^NAME=/ {print $2}' /etc/os-release")
            .unwrap_or_default()
            .trim()
            .trim_matches('"')
            .to_string();
        let version_id = run_cmds("awk -F'=' '/^VERSION_ID=/ {print $2}' /etc/os-release")
            .unwrap_or_default()
            .trim()
            .trim_matches('"')
            .to_string();
        Self { name, version_id }
    }
}

// Deprecated. Use `base::platform::linux::is_kde_session()` instead for now.
// Or we need to set the correct environment variable in the server process.
#[inline]
pub fn is_kde() -> bool {
    if let Ok(env) = std::env::var(XDG_CURRENT_DESKTOP) {
        env == DISPLAY_DESKTOP_KDE
    } else {
        false
    }
}

// Don't use `base::platform::linux::is_kde()` here.
// It's not correct in the server process.
pub fn is_kde_session() -> bool {
    std::process::Command::new(CMD_SH.as_str())
        .arg("-c")
        .arg("pgrep -f kded[0-9]+")
        .stdout(std::process::Stdio::piped())
        .output()
        .map(|o| !o.stdout.is_empty())
        .unwrap_or(false)
}

#[inline]
pub fn is_gdm_user(username: &str) -> bool {
    username == "gdm" || username == "sddm"
    // || username == "lightgdm"
}

#[inline]
pub fn is_desktop_wayland() -> bool {
    get_display_server() == DISPLAY_SERVER_WAYLAND
}

#[inline]
pub fn is_x11_or_headless() -> bool {
    !is_desktop_wayland()
}

// -1
const INVALID_SESSION: &str = "4294967295";

pub fn get_display_server() -> String {
    // Check for forced display server environment variable first
    if let Ok(forced_display) = std::env::var("RUSTDESK_FORCED_DISPLAY_SERVER") {
        return forced_display;
    }

    // Check if `loginctl` can be called successfully
    if run_loginctl(None).is_err() {
        return DISPLAY_SERVER_X11.to_owned();
    }

    let mut session = get_values_of_seat0(&[0])[0].clone();
    if session.is_empty() {
        // loginctl has not given the expected output.  try something else.
        if let Ok(sid) = std::env::var("XDG_SESSION_ID") {
            // could also execute "cat /proc/self/sessionid"
            session = sid;
        }
        if session.is_empty() {
            session = run_cmds("cat /proc/self/sessionid").unwrap_or_default();
            if session == INVALID_SESSION {
                session = "".to_owned();
            }
        }
    }
    if session.is_empty() {
        std::env::var("XDG_SESSION_TYPE").unwrap_or("x11".to_owned())
    } else {
        get_display_server_of_session(&session)
    }
}

pub fn get_display_server_of_session(session: &str) -> String {
    let mut display_server = if let Ok(output) =
        run_loginctl(Some(vec!["show-session", "-p", "Type", session]))
    // Check session type of the session
    {
        String::from_utf8_lossy(&output.stdout)
            .replace("Type=", "")
            .trim_end()
            .into()
    } else {
        "".to_owned()
    };
    if display_server.is_empty() || display_server == "tty" || display_server == "unspecified" {
        if let Ok(sestype) = std::env::var("XDG_SESSION_TYPE") {
            if !sestype.is_empty() {
                return sestype.to_lowercase();
            }
        }
        display_server = "x11".to_owned();
    }
    display_server.to_lowercase()
}

#[inline]
fn line_values(indices: &[usize], line: &str) -> Vec<String> {
    indices
        .into_iter()
        .map(|idx| line.split_whitespace().nth(*idx).unwrap_or("").to_owned())
        .collect::<Vec<String>>()
}

#[inline]
pub fn get_values_of_seat0(indices: &[usize]) -> Vec<String> {
    _get_values_of_seat0(indices, true)
}

#[inline]
pub fn get_values_of_seat0_with_gdm_wayland(indices: &[usize]) -> Vec<String> {
    _get_values_of_seat0(indices, false)
}

// Ignore "3 sessions listed."
fn ignore_loginctl_line(line: &str) -> bool {
    line.contains("sessions") || line.split(" ").count() < 4
}

fn _get_values_of_seat0(indices: &[usize], ignore_gdm_wayland: bool) -> Vec<String> {
    if let Ok(output) = run_loginctl(None) {
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            if ignore_loginctl_line(line) {
                continue;
            }
            if line.contains("seat0") {
                if let Some(sid) = line.split_whitespace().next() {
                    if is_active(sid) {
                        if ignore_gdm_wayland {
                            if is_gdm_user(line.split_whitespace().nth(2).unwrap_or(""))
                                && get_display_server_of_session(sid) == DISPLAY_SERVER_WAYLAND
                            {
                                continue;
                            }
                        }
                        return line_values(indices, line);
                    }
                }
            }
        }

        // some case, there is no seat0 https://github.com/rustdesk/rustdesk/issues/73
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            if ignore_loginctl_line(line) {
                continue;
            }
            if let Some(sid) = line.split_whitespace().next() {
                if is_active(sid) {
                    let d = get_display_server_of_session(sid);
                    if ignore_gdm_wayland {
                        if is_gdm_user(line.split_whitespace().nth(2).unwrap_or(""))
                            && d == DISPLAY_SERVER_WAYLAND
                        {
                            continue;
                        }
                    }
                    if d == "tty" || d == "unspecified" {
                        continue;
                    }
                    return line_values(indices, line);
                }
            }
        }
        return line_values(indices, "");
    }

    if let Some(values) = get_values_of_seat0_consolekit(indices, ignore_gdm_wayland) {
        return values;
    }

    line_values(indices, "")
}

pub fn is_active(sid: &str) -> bool {
    if let Ok(output) = run_loginctl(Some(vec!["show-session", "-p", "State", sid])) {
        String::from_utf8_lossy(&output.stdout).contains("active")
    } else {
        is_consolekit_session_active(sid, false)
    }
}

pub fn is_active_and_seat0(sid: &str) -> bool {
    if let Ok(output) = run_loginctl(Some(vec!["show-session", sid])) {
        String::from_utf8_lossy(&output.stdout).contains("State=active")
            && String::from_utf8_lossy(&output.stdout).contains("Seat=seat0")
    } else {
        is_consolekit_session_active(sid, true)
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct ConsoleKitSession {
    id: String,
    uid: String,
    seat: String,
    session_type: String,
    active_flag: Option<bool>,
    state_active: bool,
    x11_display: String,
    xdg_runtime_dir: String,
}

impl ConsoleKitSession {
    fn is_active(&self) -> bool {
        self.active_flag.unwrap_or(self.state_active)
    }

    fn display_server(&self) -> &str {
        if !self.session_type.is_empty()
            && self.session_type != "tty"
            && self.session_type != "unspecified"
        {
            &self.session_type
        } else if !self.x11_display.is_empty() {
            DISPLAY_SERVER_X11
        } else {
            "unspecified"
        }
    }
}

fn parse_consolekit_sessions(output: &str) -> Vec<ConsoleKitSession> {
    let mut sessions = Vec::new();
    let mut current: Option<ConsoleKitSession> = None;

    for line in output.lines() {
        if line.is_empty() {
            continue;
        }
        if !line.starts_with(char::is_whitespace) {
            if let Some(prev) = current.take() {
                sessions.push(prev);
            }
            if let Some(id) = line.trim().strip_suffix(':') {
                if !id.is_empty() {
                    current = Some(ConsoleKitSession {
                        id: id.to_owned(),
                        ..Default::default()
                    });
                }
            }
            continue;
        }
        let Some(cur) = current.as_mut() else {
            continue;
        };
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim().trim_matches('\'');
        match key {
            "unix-user" => cur.uid = val.to_owned(),
            "seat" => cur.seat = val.to_owned(),
            "session-type" => cur.session_type = val.to_lowercase(),
            "active" => cur.active_flag = Some(val.eq_ignore_ascii_case("true")),
            "session-state" => cur.state_active = val.eq_ignore_ascii_case("active"),
            "x11-display" => cur.x11_display = val.to_owned(),
            "XDG_RUNTIME_DIR" => cur.xdg_runtime_dir = val.to_owned(),
            _ => {}
        }
    }
    if let Some(last) = current {
        sessions.push(last);
    }
    sessions
}

fn list_consolekit_sessions() -> Vec<ConsoleKitSession> {
    match Command::new("ck-list-sessions").output() {
        Ok(output) if output.status.success() => {
            parse_consolekit_sessions(&String::from_utf8_lossy(&output.stdout))
        }
        _ => Vec::new(),
    }
}

fn consolekit_session_values(
    sessions: &[ConsoleKitSession],
    indices: &[usize],
    ignore_gdm_wayland: bool,
    resolve_username: impl Fn(&str) -> String,
) -> Option<Vec<String>> {
    let pick = |require_seat0: bool| -> Option<Vec<String>> {
        for s in sessions {
            if !s.is_active() {
                continue;
            }
            if require_seat0 {
                if s.seat != "seat0" {
                    continue;
                }
            } else {
                let d = s.display_server();
                if d == "tty" || d == "unspecified" {
                    continue;
                }
            }
            let username = resolve_username(&s.uid);
            if ignore_gdm_wayland
                && is_gdm_user(&username)
                && s.display_server() == DISPLAY_SERVER_WAYLAND
            {
                continue;
            }
            return Some(
                indices
                    .iter()
                    .map(|&idx| match idx {
                        0 => s.id.clone(),
                        1 => s.uid.clone(),
                        2 => username.clone(),
                        3 => s.seat.clone(),
                        _ => String::new(),
                    })
                    .collect(),
            );
        }
        None
    };
    pick(true).or_else(|| pick(false))
}

fn get_values_of_seat0_consolekit(
    indices: &[usize],
    ignore_gdm_wayland: bool,
) -> Option<Vec<String>> {
    let sessions = list_consolekit_sessions();
    consolekit_session_values(&sessions, indices, ignore_gdm_wayland, |uid| {
        uid.parse::<u32>()
            .ok()
            .and_then(get_user_by_uid)
            .map(|u| u.name().to_string_lossy().into_owned())
            .unwrap_or_default()
    })
}

fn is_consolekit_session_active(sid: &str, require_seat0: bool) -> bool {
    if sid.is_empty() {
        return false;
    }
    list_consolekit_sessions()
        .iter()
        .any(|s| s.id == sid && s.is_active() && (!require_seat0 || s.seat == "seat0"))
}

pub fn get_consolekit_session_display(sid: &str) -> Option<String> {
    if sid.is_empty() {
        return None;
    }
    list_consolekit_sessions()
        .into_iter()
        .find(|s| s.id == sid && !s.x11_display.is_empty())
        .map(|s| s.x11_display)
}

pub fn get_consolekit_session_runtime_dir(uid: &str) -> Option<String> {
    if uid.is_empty() {
        return None;
    }
    let sessions = list_consolekit_sessions();
    sessions
        .iter()
        .find(|s| {
            s.uid == uid && s.is_active() && s.seat == "seat0" && !s.xdg_runtime_dir.is_empty()
        })
        .or_else(|| {
            sessions
                .iter()
                .find(|s| s.uid == uid && s.is_active() && !s.xdg_runtime_dir.is_empty())
        })
        .map(|s| s.xdg_runtime_dir.clone())
}

// Check both "Lock" and "Switch user"
pub fn is_session_locked(sid: &str) -> bool {
    if let Ok(output) = run_loginctl(Some(vec!["show-session", sid, "--property=LockedHint"])) {
        String::from_utf8_lossy(&output.stdout).contains("LockedHint=yes")
    } else {
        false
    }
}

// **Note** that the return value here, the last character is '\n'.
// Use `run_cmds_trim_newline()` if you want to remove '\n' at the end.
pub fn run_cmds(cmds: &str) -> ResultType<String> {
    let output = std::process::Command::new(CMD_SH.as_str())
        .args(vec!["-c", cmds])
        .output()?;
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

fn run_loginctl(args: Option<Vec<&str>>) -> std::io::Result<std::process::Output> {
    if std::env::var("FLATPAK_ID").is_ok() {
        let mut l_args = CMD_LOGINCTL.to_string();
        if let Some(a) = args.as_ref() {
            l_args = format!("{} {}", l_args, a.join(" "));
        }
        let res = std::process::Command::new("flatpak-spawn")
            .args(vec![String::from("--host"), l_args])
            .output();
        if res.is_ok() {
            return res;
        }
    }
    let mut cmd = std::process::Command::new(CMD_LOGINCTL.as_str());
    if let Some(a) = args {
        return cmd.args(a).output();
    }
    cmd.output()
}

/// forever: may not work
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub fn system_message(title: &str, msg: &str, forever: bool) -> ResultType<()> {
    let cmds: HashMap<&str, Vec<&str>> = HashMap::from([
        ("notify-send", [title, msg].to_vec()),
        (
            "zenity",
            [
                "--info",
                "--timeout",
                if forever { "0" } else { "3" },
                "--title",
                title,
                "--text",
                msg,
            ]
            .to_vec(),
        ),
        ("kdialog", ["--title", title, "--msgbox", msg].to_vec()),
        (
            "xmessage",
            [
                "-center",
                "-timeout",
                if forever { "0" } else { "3" },
                title,
                msg,
            ]
            .to_vec(),
        ),
    ]);
    for (k, v) in cmds {
        if Command::new(k).args(v).spawn().is_ok() {
            return Ok(());
        }
    }
    hbb_common::bail!("failed to post system message");
}

#[derive(Debug, Clone, serde_derive::Serialize, serde_derive::Deserialize)]
pub struct WaylandDisplayInfo {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub logical_size: Option<(i32, i32)>,
    pub refresh_rate: i32,
    /// Output rotation in degrees (0/90/180/270), from `wl_output.geometry`. The mode keeps its
    /// unrotated dimensions and `logical_size` arrives already swapped, so without this field a
    /// rotated output is indistinguishable from a scaled one. Flipped variants map to their
    /// rotation. Defaulted so a serialized snapshot from an older probe child still deserializes.
    #[serde(default)]
    pub transform: i32,
}

/// The isolated socket-probe fallback, in its own file and behind the `wayland_probe` feature so
/// the base Wayland path never compiles it. The DRM login-screen build turns it on.
#[cfg(feature = "wayland_probe")]
pub mod wayland_probe;
#[cfg(feature = "wayland_probe")]
pub use wayland_probe::{wayland_display_probe_child_main, WAYLAND_DISPLAY_PROBE_ARG};

// Retrieves information about all connected displays via the Wayland protocol.
pub fn get_wayland_displays() -> ResultType<Vec<WaylandDisplayInfo>> {
    // Read before connecting: `connect_to_env` consumes `WAYLAND_SOCKET`. Only the probe fallback
    // needs this, so it is computed only when that feature is compiled in.
    #[cfg(feature = "wayland_probe")]
    let named_endpoint = wayland_probe::env_names_wayland_endpoint();
    match Connection::connect_to_env() {
        Ok(conn) => collect_wayland_displays(&conn),
        // Without the feature, the connect error is final, exactly as before this fallback existed.
        #[cfg(not(feature = "wayland_probe"))]
        Err(err) => Err(err.into()),
        #[cfg(feature = "wayland_probe")]
        Err(err) => wayland_probe::wayland_displays_from_runtime_dir(named_endpoint)
            .map_err(|fallback_err| anyhow::anyhow!("{err}; {fallback_err}")),
    }
}

/// `wl_output::Transform` as degrees. Flipped variants report their rotation ONLY: wayland
/// defines them as a vertical-axis mirror followed by the rotation, and the mirror half is
/// dropped here - a consumer correcting frames by this value serves a flipped output mirrored.
/// Said once in the log rather than silently, because no compositor of ours produces a flipped
/// output to measure the mirror half against; carrying it must wait for a measured producer.
fn transform_degrees(t: sctk::reexports::client::protocol::wl_output::Transform) -> i32 {
    use sctk::reexports::client::protocol::wl_output::Transform;
    match t {
        Transform::Normal => 0,
        Transform::_90 => 90,
        Transform::_180 => 180,
        Transform::_270 => 270,
        Transform::Flipped | Transform::Flipped90 | Transform::Flipped180
        | Transform::Flipped270 => {
            static FLIPPED_WARNED: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if !FLIPPED_WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                log::warn!(
                    "an output reports a flipped transform ({t:?}); only its rotation is \
                     corrected, the mirror is not"
                );
            }
            match t {
                Transform::Flipped90 => 90,
                Transform::Flipped180 => 180,
                Transform::Flipped270 => 270,
                _ => 0,
            }
        }
        _ => 0,
    }
}

fn collect_wayland_displays(conn: &Connection) -> ResultType<Vec<WaylandDisplayInfo>> {
    struct WaylandEnv {
        registry_state: RegistryState,
        output_state: OutputState,
    }

    impl OutputHandler for WaylandEnv {
        fn output_state(&mut self) -> &mut OutputState {
            &mut self.output_state
        }

        fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlOutput) {}
        fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlOutput) {}
        fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlOutput) {}
    }

    impl ProvidesRegistryState for WaylandEnv {
        fn registry(&mut self) -> &mut RegistryState {
            &mut self.registry_state
        }

        sctk::registry_handlers![OutputState];
    }

    sctk::delegate_output!(WaylandEnv);
    sctk::delegate_registry!(WaylandEnv);

    let (globals, mut event_queue) = globals::registry_queue_init(conn)?;
    let queue_handle = event_queue.handle();

    let registry_state = RegistryState::new(&globals);
    let output_state = OutputState::new(&globals, &queue_handle);

    let mut environment = WaylandEnv {
        registry_state,
        output_state,
    };

    event_queue.roundtrip(&mut environment)?;

    let outputs: Vec<_> = environment.output_state.outputs().collect();
    let mut display_infos = Vec::new();

    for output in outputs {
        if let Some(output_data) = output.data::<OutputData>() {
            output_data.with_output_info(|info| {
                if let Some(mode) = info.modes.iter().find(|m| m.current) {
                    // wlroots compositors leave wl_output.geometry at (0, 0) for every output and
                    // publish the real layout only through xdg-output, so taking `location` there
                    // stacks the whole desktop on the origin. Mutter fills both, so this stays a
                    // no-op on GNOME.
                    let (x, y) = info.logical_position.unwrap_or(info.location);
                    let (width, height) = mode.dimensions;
                    let refresh_rate = mode.refresh_rate;
                    let name = info.name.clone().unwrap_or_default();
                    let logical_size = info.logical_size;
                    let transform = transform_degrees(info.transform);
                    display_infos.push(WaylandDisplayInfo {
                        name,
                        x,
                        y,
                        width,
                        height,
                        logical_size,
                        refresh_rate,
                        transform,
                    });
                }
            });
        }
    }

    Ok(display_infos)
}

/// Escape a string for safe use in shell commands by wrapping in single quotes.
///
/// This function handles the edge case of single quotes within the string by:
/// 1. Ending the current single-quoted section
/// 2. Adding an escaped single quote
/// 3. Starting a new single-quoted section
///
/// Example: "it's here" -> "'it'\''s here'"
#[inline]
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace("'", "'\\''"))
}

/// Get the current user's home directory via getpwuid (trusted source).
///
/// This function uses the system's password database (via `getpwuid`) to retrieve
/// the home directory, avoiding the security risk of relying on the `HOME`
/// environment variable which can be manipulated by untrusted input.
///
/// # Returns
/// - `Some(PathBuf)` if the home directory was found and exists
/// - `None` if the user lookup failed or the directory doesn't exist
///
/// # Security
/// This function is designed to be safe against confused-deputy attacks where
/// an attacker might manipulate environment variables to influence privileged
/// operations.
pub fn get_home_dir_trusted() -> Option<PathBuf> {
    let uid = get_current_uid();
    match get_user_by_uid(uid) {
        Some(user) => {
            let home = user.home_dir();
            if Path::is_dir(home) {
                Some(PathBuf::from(home))
            } else {
                log::warn!(
                    "Home directory for uid {} does not exist or is not a directory: {:?}",
                    uid,
                    home
                );
                None
            }
        }
        None => {
            log::warn!("Failed to get user info for uid {}", uid);
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test get_home_dir_trusted: returns valid path and ignores HOME env var
    #[test]
    fn test_get_home_dir_trusted() {
        let original_home = std::env::var("HOME").ok();

        // Set HOME to a fake/malicious path
        std::env::set_var("HOME", "/tmp/fake_malicious_home");
        let result = get_home_dir_trusted();

        // Restore original HOME
        match original_home {
            Some(home) => std::env::set_var("HOME", home),
            None => std::env::remove_var("HOME"),
        }

        // Verify: returns valid path that is NOT the fake HOME
        if let Some(path) = result {
            assert!(path.is_absolute(), "Path should be absolute: {:?}", path);
            assert!(path.is_dir(), "Path should be a directory: {:?}", path);
            assert_ne!(
                path.to_string_lossy(),
                "/tmp/fake_malicious_home",
                "Should not use HOME env var"
            );
        }
    }

    /// Test shell_quote with single quotes (the tricky case)
    #[test]
    fn test_shell_quote_single_quotes() {
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote("don't stop"), "'don'\\''t stop'");
    }

    /// Test shell_quote with shell metacharacters
    #[test]
    fn test_shell_quote_metacharacters() {
        // These should all be safely quoted
        assert_eq!(shell_quote("test;rm -rf /"), "'test;rm -rf /'");
        assert_eq!(shell_quote("$(whoami)"), "'$(whoami)'");
        assert_eq!(shell_quote("`id`"), "'`id`'");
        assert_eq!(shell_quote("a && b"), "'a && b'");
        assert_eq!(shell_quote("a | b"), "'a | b'");
    }

    #[test]
    fn test_parse_consolekit_sessions_ghostbsd() {
        let output = "\
Session1:
\tunix-user = '1000'
\tseat = 'seat0'
\tsession-type = 'unspecified'
\tsession-state = 'online'
\tactive = FALSE
\tx11-display = ''
\tXDG_RUNTIME_DIR = '/var/run/xdg/other'
Session2:
\tunix-user = '1001'
\trealname = 'Test User'
\tseat = 'seat0'
\tsession-type = 'unspecified'
\tsession-class = 'user'
\tsession-state = 'active'
\tactive = TRUE
\tx11-display = ':0'
\tXDG_RUNTIME_DIR = '/var/run/xdg/alice'
";
        let sessions = parse_consolekit_sessions(output);
        assert_eq!(sessions.len(), 2);
        assert!(!sessions[0].is_active());
        assert!(sessions[1].is_active());
        assert_eq!(sessions[1].id, "Session2");
        assert_eq!(sessions[1].uid, "1001");
        assert_eq!(sessions[1].seat, "seat0");
        assert_eq!(sessions[1].x11_display, ":0");
        assert_eq!(sessions[1].xdg_runtime_dir, "/var/run/xdg/alice");
        assert_eq!(sessions[1].display_server(), DISPLAY_SERVER_X11);

        let values = consolekit_session_values(&sessions, &[0, 1, 2], true, |uid| {
            if uid == "1001" {
                "alice".to_owned()
            } else {
                String::new()
            }
        });
        assert_eq!(
            values,
            Some(vec![
                "Session2".to_owned(),
                "1001".to_owned(),
                "alice".to_owned(),
            ])
        );
    }
}
