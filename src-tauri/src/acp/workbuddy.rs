use std::path::{Path, PathBuf};

pub const INSTALL_URL: &str = "https://www.workbuddy.cn/";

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
