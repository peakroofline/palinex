//! Agents that run in WSL keep their history in the Linux file system. Windows
//! can read it at `\\wsl.localhost\<distro>`. To open a file there starts the
//! distro, so nothing here touches a stopped distro unless the user asks.

use std::path::{Path, PathBuf, MAIN_SEPARATOR_STR};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

/// Windows 11 uses the first name. Older versions know only the second.
const SHARES: [&str; 2] = [r"\\wsl.localhost", r"\\wsl$"];
/// Distros that belong to a container program and have no agents.
const NOT_FOR_USERS: [&str; 3] = ["docker-desktop", "podman-machine", "rancher-desktop"];
const LIST_AGE: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WslConfig {
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Stopped distros that this scan may start.
    #[serde(skip)]
    pub start: Vec<String>,
}

fn yes() -> bool {
    true
}

impl Default for WslConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            start: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Distro {
    pub name: String,
    pub running: bool,
}

static LIST: Mutex<Option<(Instant, Vec<Distro>)>> = Mutex::new(None);
/// Distros that a scan reads now. They can look stopped for a moment.
static IN_USE: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Tests use a folder with one folder for each distro. A file
/// `<distro>.stopped` next to it means that the distro does not run.
fn test_root() -> Option<PathBuf> {
    if cfg!(debug_assertions) {
        std::env::var_os("PALINEX_WSL_ROOT").map(PathBuf::from)
    } else {
        None
    }
}

fn shares() -> Vec<PathBuf> {
    match test_root() {
        Some(root) => vec![root],
        None => SHARES.iter().map(PathBuf::from).collect(),
    }
}

/// The output of a Windows program. It is UTF-16 in older versions of WSL.
fn decode(bytes: &[u8]) -> String {
    if !bytes.contains(&0) {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let wide: Vec<u16> = (0..bytes.len() / 2)
        .map(|i| u16::from_le_bytes([bytes[2 * i], bytes[2 * i + 1]]))
        .collect();
    String::from_utf16_lossy(&wide)
}

fn output(program: &str, args: &[&str]) -> Option<String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .env("WSL_UTF8", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().ok()?;
    // The lists are short, so the program never waits for a reader.
    let started = Instant::now();
    while child.try_wait().ok()?.is_none() {
        if started.elapsed() > Duration::from_secs(5) {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Some(decode(&child.wait_with_output().ok()?.stdout))
}

/// Names in the answer of `reg query ... /v DistributionName`.
fn registered(answer: &str) -> Vec<String> {
    answer
        .lines()
        .filter_map(|line| {
            let (key, name) = line.trim().split_once("REG_SZ")?;
            (key.trim() == "DistributionName").then(|| name.trim().to_string())
        })
        .filter(|name| !name.is_empty() && !NOT_FOR_USERS.iter().any(|p| name.starts_with(p)))
        .collect()
}

fn read_list() -> Vec<Distro> {
    if let Some(root) = test_root() {
        let mut found: Vec<Distro> = std::fs::read_dir(&root)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.path().is_dir())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .map(|name| Distro {
                running: !root.join(format!("{name}.stopped")).exists(),
                name,
            })
            .collect();
        found.sort_by(|a, b| a.name.cmp(&b.name));
        return found;
    }
    if !cfg!(windows) || cfg!(test) {
        return Vec::new();
    }
    // Without WSL, `wsl.exe` offers to install it. The registry does not.
    let names = output(
        "reg",
        &[
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Lxss",
            "/s",
            "/v",
            "DistributionName",
        ],
    )
    .map(|answer| registered(&answer))
    .unwrap_or_default();
    if names.is_empty() {
        return Vec::new();
    }
    let running = output("wsl.exe", &["--list", "--running", "--quiet"]).unwrap_or_default();
    names
        .into_iter()
        .map(|name| Distro {
            running: running.lines().any(|line| line.trim() == name),
            name,
        })
        .collect()
}

/// The installed distros. This does not start one.
pub fn distros() -> Vec<Distro> {
    let mut list = LIST.lock().unwrap();
    if let Some((at, found)) = list.as_ref() {
        if at.elapsed() < LIST_AGE {
            return found.clone();
        }
    }
    let found = read_list();
    *list = Some((Instant::now(), found.clone()));
    found
}

/// The home folders in all running distros, and in those that `config` starts.
/// Call `scan_ended` when the scan has read them.
pub fn homes(config: &WslConfig) -> Vec<PathBuf> {
    if !config.enabled {
        return Vec::new();
    }
    let mut homes = Vec::new();
    for distro in distros() {
        if !distro.running && !config.start.contains(&distro.name) {
            continue;
        }
        if let Some(root) = test_root() {
            let _ = std::fs::remove_file(root.join(format!("{}.stopped", distro.name)));
        }
        let Some(root) = shares()
            .into_iter()
            .map(|share| share.join(&distro.name))
            .find(|root| root.is_dir())
        else {
            continue;
        };
        IN_USE.lock().unwrap().push(distro.name);
        let users = std::fs::read_dir(root.join("home"));
        homes.extend(users.into_iter().flatten().flatten().map(|e| e.path()));
        homes.push(root.join("root"));
    }
    homes
}

pub fn scan_ended() {
    IN_USE.lock().unwrap().clear();
    *LIST.lock().unwrap() = None;
    let _ = std::fs::remove_dir_all(copies());
}

/// A path inside a distro.
#[derive(Debug, PartialEq)]
struct Place {
    /// The folder of the distro, with `/`.
    root: String,
    distro: String,
    /// The path as Linux knows it.
    inside: String,
}

fn place(path: &str) -> Option<Place> {
    let path = path.trim().replace('\\', "/");
    let path = match path.strip_prefix("//?/UNC/") {
        Some(rest) => format!("//{rest}"),
        None => path,
    };
    shares().iter().find_map(|share| {
        let share = share.to_string_lossy().replace('\\', "/");
        let share = share.trim_end_matches('/');
        let head = path.get(..share.len())?;
        let rest = path.get(share.len()..)?.strip_prefix('/')?;
        if !head.eq_ignore_ascii_case(share) {
            return None;
        }
        let distro = rest.split('/').next().filter(|name| !name.is_empty())?;
        Some(Place {
            root: format!("{head}/{distro}"),
            distro: distro.to_string(),
            inside: rest[distro.len()..].trim_end_matches('/').to_string(),
        })
    })
}

pub fn distro_of(path: &str) -> Option<String> {
    place(path).map(|place| place.distro)
}

/// True when a look at this path would start a distro. Callers must then use
/// what they know already, and must not treat the path as missing.
pub fn asleep(path: &Path) -> bool {
    let Some(place) = place(&path.to_string_lossy()) else {
        return false;
    };
    let same = |name: &str| name.eq_ignore_ascii_case(&place.distro);
    if IN_USE.lock().unwrap().iter().any(|name| same(name)) {
        return false;
    }
    !distros().iter().any(|d| d.running && same(&d.name))
}

/// `is_dir` that does not start a distro.
pub fn is_dir(path: &Path) -> bool {
    !asleep(path) && path.is_dir()
}

/// `/mnt/c/work` is `C:/work`.
fn drive_path(path: &str) -> Option<String> {
    let rest = path.strip_prefix("/mnt/")?;
    let drive = rest.chars().next().filter(char::is_ascii_alphabetic)?;
    let rest = &rest[1..];
    (rest.is_empty() || rest.starts_with('/')).then(|| {
        format!(
            "{}:/{}",
            drive.to_ascii_uppercase(),
            rest.trim_start_matches('/')
        )
    })
}

/// The Windows form of a path that a program in WSL wrote to the file `log`.
/// `None` when the file is not in WSL, or the path is not a full Linux path.
pub fn windows_path(log: &str, path: &str) -> Option<String> {
    let place = place(log)?;
    let path = path.trim();
    if !path.starts_with('/') || path.starts_with("//") {
        return None;
    }
    let mapped = drive_path(path).unwrap_or_else(|| format!("{}{path}", place.root));
    Some(mapped.replace('/', MAIN_SEPARATOR_STR))
}

/// The path that a program in WSL uses for a Windows path.
pub fn linux_path(path: &str) -> Option<String> {
    if let Some(place) = place(path) {
        return Some(place.inside).filter(|inside| !inside.is_empty());
    }
    let path = path.trim().replace('\\', "/");
    let path = path.strip_prefix("//?/").unwrap_or(&path);
    let (drive, rest) = path.split_once(":/")?;
    let letter = drive.chars().next().filter(char::is_ascii_alphabetic)?;
    (drive.len() == 1).then(|| {
        format!("/mnt/{}/{rest}", letter.to_ascii_lowercase())
            .trim_end_matches('/')
            .to_string()
    })
}

/// A path from a tool call, written like `root` when it is inside `root`.
/// Agents in WSL log Linux paths, and the project has a Windows path.
pub fn like_root(path: &str, root: &str) -> String {
    let inside = path
        .starts_with('/')
        .then(|| linux_path(root))
        .flatten()
        .and_then(|linux| path.strip_prefix(&linux).map(str::to_string))
        .filter(|rest| rest.is_empty() || rest.starts_with('/'));
    match inside {
        Some(rest) => format!("{}{rest}", root.trim().trim_end_matches(['/', '\\'])),
        None => path.to_string(),
    }
}

fn copies() -> PathBuf {
    std::env::temp_dir().join(format!("palinex-wsl-{}", std::process::id()))
}

/// Remove copies that a stopped Palinex left behind.
pub fn remove_old_copies() {
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let ours = entry
            .file_name()
            .to_string_lossy()
            .starts_with("palinex-wsl-");
        let old = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .is_ok_and(|at| {
                at.elapsed()
                    .is_ok_and(|age| age > Duration::from_secs(86_400))
            });
        if ours && old {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// SQLite cannot read a live database through the WSL file share. Copy it, with
/// the changes that are not in the main file yet. `None` for other paths.
pub fn local_copy(database: &Path) -> Result<Option<PathBuf>> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    if place(&database.to_string_lossy()).is_none() {
        return Ok(None);
    }
    let folder = copies().join(NEXT.fetch_add(1, Ordering::Relaxed).to_string());
    std::fs::create_dir_all(&folder)?;
    let copy = folder.join("copy.db");
    let wal = |path: &Path| {
        let mut name = path.as_os_str().to_os_string();
        name.push("-wal");
        PathBuf::from(name)
    };
    for _ in 0..3 {
        let before = crate::adapters::sqlite_fingerprint(database);
        std::fs::copy(database, &copy)
            .with_context(|| format!("failed to copy {}", database.display()))?;
        let _ = std::fs::remove_file(wal(&copy));
        if wal(database).exists() {
            std::fs::copy(wal(database), wal(&copy))?;
        }
        if crate::adapters::sqlite_fingerprint(database) == before {
            return Ok(Some(copy));
        }
    }
    bail!(
        "{} changed during each copy. The next scan tries again.",
        database.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = r"\\wsl.localhost\Ubuntu\home\ann\.claude\projects\-home-ann-app\a.jsonl";

    #[test]
    fn linux_paths_become_windows_paths() {
        let native = |path: &str| path.replace('/', MAIN_SEPARATOR_STR);
        let map = |path| windows_path(LOG, path);
        assert_eq!(map("/mnt/c/work/app").unwrap(), native("C:/work/app"));
        assert_eq!(map("/mnt/c").unwrap(), native("C:/"));
        assert_eq!(
            map("/home/ann/app").unwrap(),
            native("//wsl.localhost/Ubuntu/home/ann/app")
        );
        // A folder in /mnt that is not a drive stays in the distro.
        assert_eq!(
            map("/mnt/data/app").unwrap(),
            native("//wsl.localhost/Ubuntu/mnt/data/app")
        );
        assert_eq!(map("src/main.rs"), None);
        assert_eq!(map(r"C:\work"), None);
        // A log on Windows can hold the same text, for example from Git Bash.
        assert_eq!(windows_path(r"C:\Users\ann\a.jsonl", "/mnt/c/work"), None);
    }

    #[test]
    fn both_share_names_and_the_long_form_are_known() {
        for path in [
            r"\\wsl.localhost\Ubuntu-24.04\home\ann",
            "//WSL.localhost/Ubuntu-24.04/home/ann/",
            r"\\wsl$\Ubuntu-24.04\home\ann",
            r"\\?\UNC\wsl.localhost\Ubuntu-24.04\home\ann",
        ] {
            let place = place(path).expect(path);
            assert_eq!(place.distro, "Ubuntu-24.04");
            assert_eq!(place.inside, "/home/ann");
        }
        for path in [
            r"\\server\share\x",
            r"C:\wsl",
            "/home/ann",
            r"\\wsl.localhost",
        ] {
            assert_eq!(place(path), None, "{path}");
        }
    }

    #[test]
    fn tool_paths_match_the_project_folder() {
        let project = "//wsl.localhost/Ubuntu/home/ann/app";
        assert_eq!(
            like_root("/home/ann/app/src/x.rs", project),
            format!("{project}/src/x.rs")
        );
        assert_eq!(like_root("/mnt/c/app/x.rs", "C:/app"), "C:/app/x.rs");
        // Paths outside the project stay as they are.
        for path in ["/home/ann/app-2/x.rs", "/usr/bin/env", "src/x.rs"] {
            assert_eq!(like_root(path, project), path);
        }
        assert_eq!(like_root("/work/app/x.rs", "/work/app"), "/work/app/x.rs");
    }

    #[test]
    fn lists_are_read_in_each_form() {
        let utf16: Vec<u8> = "Ubuntu\r\nDebian\r\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(decode(&utf16), "Ubuntu\r\nDebian\r\n");
        assert_eq!(decode(b"Ubuntu\n"), "Ubuntu\n");

        let answer = r"
HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Lxss\{1}
    DistributionName    REG_SZ    Ubuntu

HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Lxss\{2}
    DistributionName    REG_SZ    docker-desktop-data

End of search: 2 match(es) found.";
        assert_eq!(registered(answer), ["Ubuntu"]);
    }

    #[test]
    fn a_path_in_a_stopped_distro_is_not_opened() {
        // The list of distros is always empty in unit tests.
        assert!(asleep(Path::new(LOG)));
        assert!(!is_dir(Path::new(LOG)));
        assert!(!asleep(Path::new(r"C:\work")));
    }
}
