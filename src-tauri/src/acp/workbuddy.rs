use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use sea_orm::DatabaseConnection;

use crate::db::{error::DbError, service::agent_setting_service};
use crate::models::agent::AgentType;

mod ipc;
pub(crate) use ipc::ProbeError;

pub const INSTALL_URL: &str = "https://www.workbuddy.cn/";
pub const NO_AUTO_LAUNCH_ENV: &str = "CODEG_WORKBUDDY_NO_AUTO_LAUNCH";
pub const DESKTOP_REQUIRED_CODE: &str = "workbuddy_desktop_required";

// Linearize the setting write with the bridge's final DB read and OS spawn.
pub(crate) static LAUNCH_SETTINGS_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) async fn read_no_auto_launch(db: &DatabaseConnection) -> Result<bool, DbError> {
    let setting = agent_setting_service::get_by_agent_type(db, AgentType::WorkBuddy).await?;
    let env = crate::commands::acp::build_runtime_env_from_setting(
        AgentType::WorkBuddy,
        setting.as_ref(),
        None,
    );
    Ok(no_auto_launch(&env))
}

pub(super) async fn prepare_launch_env(
    db: &DatabaseConnection,
    runtime_env: &mut BTreeMap<String, String>,
) -> Result<(bool, tokio::sync::MutexGuard<'static, ()>), DbError> {
    let guard = LAUNCH_SETTINGS_LOCK.lock().await;
    let enabled = read_no_auto_launch(db).await?;
    runtime_env.retain(|name, _| !name.eq_ignore_ascii_case(NO_AUTO_LAUNCH_ENV));
    runtime_env.insert(NO_AUTO_LAUNCH_ENV.into(), toggle_env_value(enabled).into());
    Ok((enabled, guard))
}

pub(crate) fn toggle_env_value(enabled: bool) -> &'static str {
    if enabled { "1" } else { "0" }
}

fn launch_env_value(runtime_env: &BTreeMap<String, String>, key: &str) -> Option<String> {
    // The spawn applies the sorted env map in order. Windows treats aliases
    // with different casing as the same key, so the last entry wins.
    #[cfg(windows)]
    let configured = runtime_env
        .iter()
        .rev()
        .find_map(|(name, value)| name.eq_ignore_ascii_case(key).then_some(value));
    #[cfg(not(windows))]
    let configured = runtime_env.get(key);
    configured
        .cloned()
        .or_else(|| std::env::var(key).ok())
}

pub(crate) fn no_auto_launch(runtime_env: &BTreeMap<String, String>) -> bool {
    runtime_env
        .get(NO_AUTO_LAUNCH_ENV)
        .cloned()
        .or_else(|| launch_env_value(runtime_env, NO_AUTO_LAUNCH_ENV))
        .is_some_and(|value| {
            value.trim() == "1" || value.trim().eq_ignore_ascii_case("true")
        })
}

fn config_home(runtime_env: &BTreeMap<String, String>) -> Option<PathBuf> {
    let home_key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    launch_env_value(runtime_env, "WORKBUDDY_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            launch_env_value(runtime_env, home_key)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .or_else(dirs::home_dir)
                .map(|home| home.join(".workbuddy"))
        })
}

pub(crate) async fn probe_desktop(runtime_env: &BTreeMap<String, String>) -> Result<(), ProbeError> {
    match config_home(runtime_env) {
        Some(config_dir) => ipc::probe(config_dir, runtime_env).await,
        None => Err(ProbeError::Invalid("Could not resolve the WorkBuddy configuration directory")),
    }
}

#[cfg(feature = "tauri-runtime")]
pub(crate) fn launch_desktop(
    runtime_env: &BTreeMap<String, String>,
) -> Result<(), crate::app_error::AppCommandError> {
    use crate::app_error::{AppCommandError, AppErrorCode};

    let executable = installed_executable()
        .filter(|path| path.is_file())
        .ok_or_else(|| {
            AppCommandError::new(
                AppErrorCode::NotFound,
                "WorkBuddy desktop is not installed.",
            )
        })?;
    let mut command = std::process::Command::new(&executable);
    if let Some(parent) = executable.parent() {
        command.current_dir(parent);
    }
    if let Some(home) = config_home(runtime_env) {
        command.env("WORKBUDDY_HOME", home);
    }
    command
        .env_remove("ELECTRON_RUN_AS_NODE")
        .env_remove("NODE_OPTIONS")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|err| {
            AppCommandError::new(
                AppErrorCode::ExternalCommandFailed,
                "Could not start WorkBuddy desktop.",
            )
            .with_detail(err.to_string())
        })?;
    Ok(())
}

#[cfg(windows)]
fn valid_executable(path: &Path) -> bool {
    let supported_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            name.eq_ignore_ascii_case("WorkBuddy.exe") || name.eq_ignore_ascii_case("WorkBuddyAI.exe")
        });
    supported_name
        && path.is_absolute()
        && path.is_file()
        && path.parent().is_some_and(|directory| {
            directory
                .join("resources/app.asar.unpacked/cli/bin/codebuddy")
                .is_file()
        })
}

#[cfg(windows)]
fn run_powershell(script: &str, target: Option<&Path>) -> Option<String> {
    use std::os::windows::process::CommandExt;

    let windows = std::env::var_os("SystemRoot")?;
    let powershell = PathBuf::from(windows)
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let mut command = std::process::Command::new(powershell);
    command
        .creation_flags(0x08000000) // CREATE_NO_WINDOW
        .args(["-NoProfile", "-NonInteractive", "-Command", script]);
    if let Some(path) = target {
        command.env("CODEG_WORKBUDDY_VERSION_TARGET", path);
    }
    let result = command.output().ok()?;
    result
        .status
        .success()
        .then(|| String::from_utf8_lossy(&result.stdout).into_owned())
}

/// Locate the WorkBuddy runtime through Windows' install locations and the
/// running desktop process. Selecting a WorkBuddy executable is independent of
/// authorizing a session, which the bridge negotiates with WorkBuddy itself.
pub fn installed_executable() -> Option<PathBuf> {
    #[cfg(not(windows))]
    return None;
    #[cfg(windows)]
    {
        if let Some(path) = std::env::var_os("CODEG_WORKBUDDY_EXECUTABLE").map(PathBuf::from) {
            if valid_executable(&path) {
                return Some(path);
            }
        }

        let roots = [
            std::env::var_os("LOCALAPPDATA").map(|dir| PathBuf::from(dir).join("Programs")),
            std::env::var_os("ProgramFiles").map(PathBuf::from),
            std::env::var_os("ProgramFiles(x86)").map(PathBuf::from),
        ];
        for root in roots.into_iter().flatten() {
            for name in ["WorkBuddy", "WorkBuddyAI"] {
                let candidate = root.join(name).join(format!("{name}.exe"));
                if valid_executable(&candidate) {
                    return Some(candidate);
                }
            }
        }

        let candidates = run_powershell(
            r#"
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
Get-Process -Name 'WorkBuddy','WorkBuddyAI' -ErrorAction SilentlyContinue |
    ForEach-Object { $_.Path }
$keys = @(
    'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*',
    'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*',
    'HKLM:\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*'
)
Get-ItemProperty -Path $keys -ErrorAction SilentlyContinue |
    Where-Object { $_.DisplayName -like 'WorkBuddy*' } |
    Sort-Object @{ Expression = { $_.DisplayName -like 'WorkBuddyAI*' } } |
    ForEach-Object {
        if ($_.InstallLocation) {
            Join-Path $_.InstallLocation 'WorkBuddy.exe'
            Join-Path $_.InstallLocation 'WorkBuddyAI.exe'
        }
        if ($_.DisplayIcon) {
            $_.DisplayIcon -replace ',\s*-?\d+$','' | ForEach-Object { $_.Trim('"') }
        }
    }
"#,
            None,
        )?;
        candidates
            .lines()
            .map(|line| PathBuf::from(line.trim()))
            .find(|path| valid_executable(path))
    }
}

pub fn installed_version(path: &Path) -> Option<String> {
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
    #[cfg(windows)]
    {
        let output = run_powershell(
            r#"[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
(Get-Item -LiteralPath $env:CODEG_WORKBUDDY_VERSION_TARGET -ErrorAction Stop).VersionInfo.ProductVersion"#,
            Some(path),
        )?;
        let version = output.trim();
        (!version.is_empty()
            && version.len() <= 64
            && version.chars().all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '-' | '.' | '+')
            }))
        .then(|| version.to_owned())
    }
}

pub fn bridge_script() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let bundled = exe.parent()?.join("workbuddy-acp/bridge.mjs");
    if bundled.is_file() {
        return Some(bundled);
    }
    #[cfg(debug_assertions)]
    {
        let source = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources/workbuddy-acp/bridge.mjs");
        if source.is_file() {
            return Some(source);
        }
    }
    None
}
