@echo off
setlocal EnableExtensions DisableDelayedExpansion
chcp 65001 >nul
set "CODEG_BUILD_ENTRY=%~f0"
set "CODEG_BUILD_NO_PAUSE=0"
set "CODEG_BUILD_ARGS="
:parse_args
if "%~1"=="" goto run_ps
if /I "%~1"=="--no-pause" set "CODEG_BUILD_NO_PAUSE=1"
if /I "%~1"=="--help" set "CODEG_BUILD_NO_PAUSE=1"
if /I "%~1"=="-h" set "CODEG_BUILD_NO_PAUSE=1"
if defined CODEG_BUILD_ARGS (
    set "CODEG_BUILD_ARGS=%CODEG_BUILD_ARGS%|%~1"
) else (
    set "CODEG_BUILD_ARGS=%~1"
)
shift
goto parse_args
:run_ps
"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoLogo -NoProfile -Command "$file = [IO.File]::ReadAllText($env:CODEG_BUILD_ENTRY, [Text.UTF8Encoding]::new($false)); $marker = [regex]::Match($file, '(?m)^# Codeg build script\r?$'); if (-not $marker.Success) { exit 1 }; & ([scriptblock]::Create($file.Substring($marker.Index + $marker.Length)))"
set "CODEG_BUILD_EXIT=%errorlevel%"
if "%CODEG_BUILD_NO_PAUSE%"=="0" pause
exit /b %CODEG_BUILD_EXIT%

# Codeg build script
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$status = 1
$scratch = $null
$transcriptStarted = $false
$logFile = $null

function Show-Usage {
    @'
Codeg Windows x64 一键编译与打包脚本 (build-codeg.cmd)

用法:
  build-codeg.cmd [选项]

选项:
  --check-only     仅检查工具链、内存、磁盘与 NSIS 环境，不执行编译
  --force          忽略剩余虚拟内存不足的拦截警告，强行继续编译
  --full-opt       使用默认完整优化 (opt-level=3) 替代低内存编译参数 (建议 32GB+ 内存)
  --skip-install   跳过 pnpm install (仅当 node_modules 已就绪时)
  --skip-frontend  跳过前端构建 pnpm build (仅当 out\index.html 已存在时)
  --skip-sidecars  跳过伴生程序编译 (仅当 3 个 sidecar 均已就绪时)
  --no-pause       结束时不暂停等待按键
  -h, --help       显示本帮助信息

环境变量:
  CODEG_WINDOWS_BUILD_ENV   指定自定义构建环境脚本 (.ps1)
  CODEG_MIN_FREE_COMMIT_GB  最低可用虚拟内存阈值 (默认 14 GB)
'@ | Write-Host
}

function Get-MemorySnapshot {
    $os = Get-CimInstance -ClassName Win32_OperatingSystem
    $totalPhysGB = [math]::Round($os.TotalVisibleMemorySize / 1MB, 2)
    $freePhysGB = [math]::Round($os.FreePhysicalMemory / 1MB, 2)
    $totalCommitGB = [math]::Round($os.TotalVirtualMemorySize / 1MB, 2)
    $freeCommitGB = [math]::Round($os.FreeVirtualMemory / 1MB, 2)
    return [pscustomobject]@{
        TotalPhysGB   = $totalPhysGB
        FreePhysGB    = $freePhysGB
        TotalCommitGB = $totalCommitGB
        FreeCommitGB  = $freeCommitGB
    }
}

function Set-DefaultEnv([string]$Name, [string]$Value) {
    $current = [Environment]::GetEnvironmentVariable($Name, 'Process')
    if ([string]::IsNullOrWhiteSpace($current)) {
        [Environment]::SetEnvironmentVariable($Name, $Value, 'Process')
    }
}

try {
    $rawArgs = if ($env:CODEG_BUILD_ARGS) { $env:CODEG_BUILD_ARGS -split '\|' } else { @() }
    $optHelp = $false
    $optCheckOnly = $false
    $optForce = $false
    $optFullOpt = $false
    $optSkipInstall = $false
    $optSkipFrontend = $false
    $optSkipSidecars = $false

    foreach ($arg in $rawArgs) {
        if ([string]::IsNullOrWhiteSpace($arg)) { continue }
        switch ($arg.ToLowerInvariant()) {
            '--no-pause'      { }
            '--check-only'    { $optCheckOnly = $true }
            '--force'         { $optForce = $true }
            '--full-opt'      { $optFullOpt = $true }
            '--skip-install'  { $optSkipInstall = $true }
            '--skip-frontend' { $optSkipFrontend = $true }
            '--skip-sidecars' { $optSkipSidecars = $true }
            '--help'          { $optHelp = $true }
            '-h'              { $optHelp = $true }
            default           { throw "未知参数: $arg（运行 build-codeg.cmd --help 查看可用选项）" }
        }
    }

    if ($optHelp) {
        Show-Usage
        $status = 0
    } else {
    $source = Split-Path -Parent $env:CODEG_BUILD_ENTRY
    Set-Location -LiteralPath $source
    if (-not $optCheckOnly) {
        $logFile = Join-Path $source 'build-codeg.log'
        try {
            Start-Transcript -Path $logFile -Force | Out-Null
            $transcriptStarted = $true
        } catch {
            $logFile = $null
        }
    }
    $manifest = Join-Path $source 'src-tauri\Cargo.toml'
    if (-not (Test-Path -LiteralPath $manifest -PathType Leaf)) {
        throw '请把 build-codeg.cmd 放在 Codeg 源码根目录。'
    }
    $package = Get-Content -LiteralPath 'package.json' -Raw | ConvertFrom-Json
    if ($package.packageManager -notlike 'pnpm@*') {
        throw 'Codeg 的 package.json 未指定 pnpm 版本。'
    }
    $expectedPnpm = $package.packageManager -replace '^pnpm@', '' -replace '\+.*$', ''

    $portableEnv = $env:CODEG_WINDOWS_BUILD_ENV
    if (-not $portableEnv -and -not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        $localEnv = 'D:\项目\通用agent\.codeg-upgrade-20261125\build-env.ps1'
        if (Test-Path -LiteralPath $localEnv -PathType Leaf) { $portableEnv = $localEnv }
    }
    $portableStoreDir = $null
    if ($portableEnv) {
        if (-not (Test-Path -LiteralPath $portableEnv -PathType Leaf)) {
            throw "指定的构建环境脚本不存在: $portableEnv"
        }
        Write-Host "[环境] 加载便携构建环境: $portableEnv"
        . $portableEnv
        $portableRoot = Split-Path -Parent $portableEnv
        $candidateStore = Join-Path $portableRoot 'p'
        if (Test-Path -LiteralPath (Join-Path $candidateStore 'v11') -PathType Container) {
            $portableStoreDir = $candidateStore
        }
        if ($env:RUSTUP_HOME) {
            $portableBin = Join-Path $env:RUSTUP_HOME 'toolchains\stable-x86_64-pc-windows-msvc\bin'
            if (Test-Path -LiteralPath (Join-Path $portableBin 'cargo.exe') -PathType Leaf) {
                $env:Path = "$portableBin;$env:Path"
            }
        }
    }

    $node = Get-Command node.exe -ErrorAction SilentlyContinue
    if (-not $node) {
        throw '找不到 Node.js，请安装项目所需的 Node.js 24。'
    }
    $nodeVersion = ((& $node.Source -v) | Select-Object -Last 1).Trim()

    $cargo = Get-Command cargo -ErrorAction SilentlyContinue
    if (-not $cargo) { throw '找不到 Cargo，请安装 Rust 的 Windows MSVC 工具链。' }
    $rustc = Get-Command rustc -ErrorAction SilentlyContinue
    if (-not $rustc) { throw '找不到 rustc，请检查 Rust 工具链安装。' }
    $rustcVersion = ((& $rustc.Source --version) | Select-Object -Last 1).Trim()

    $linkerPath = $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER
    if (-not $linkerPath) {
        $linkCmd = Get-Command link.exe -ErrorAction SilentlyContinue
        if ($linkCmd) { $linkerPath = $linkCmd.Source }
    }

    # 低内存编译保护（避免 16GB 以下物理内存机器在编译 codeg_lib 时 OOM）
    Set-DefaultEnv 'CARGO_BUILD_JOBS' '1'
    Set-DefaultEnv 'NODE_OPTIONS' '--max-old-space-size=4096'
    Set-DefaultEnv 'NEXT_TELEMETRY_DISABLED' '1'
    if (-not $optFullOpt) {
        Set-DefaultEnv 'CARGO_PROFILE_RELEASE_DEBUG' '0'
        Set-DefaultEnv 'CARGO_PROFILE_RELEASE_LTO' 'false'
        Set-DefaultEnv 'CARGO_PROFILE_RELEASE_OPT_LEVEL' '1'
        Set-DefaultEnv 'CARGO_PROFILE_RELEASE_CODEGEN_UNITS' '1'
        Set-DefaultEnv 'CARGO_PROFILE_RELEASE_INCREMENTAL' 'false'
    }

    $triple = 'x86_64-pc-windows-msvc'
    $env:TAURI_TARGET_TRIPLE = $triple
    $cargoJson = & $cargo.Source metadata --no-deps --format-version 1 --manifest-path $manifest
    if ($LASTEXITCODE -ne 0) {
        $status = $LASTEXITCODE
        throw 'Cargo 无法读取构建目录。'
    }
    $targetDir = ($cargoJson | ConvertFrom-Json).target_directory
    $bundleDir = Join-Path $targetDir "$triple\release\bundle\nsis"

    # 准备 pnpm
    $tempRoot = (Get-Item -LiteralPath ([IO.Path]::GetTempPath())).FullName.TrimEnd('\')
    $scratch = Join-Path $tempRoot ('codeg-build-' + [Guid]::NewGuid().ToString('N'))
    [IO.Directory]::CreateDirectory($scratch) | Out-Null
    $corepack = Get-Command corepack.cmd -ErrorAction SilentlyContinue
    if ($corepack) {
        & $corepack.Source enable --install-directory $scratch pnpm
        if ($LASTEXITCODE -ne 0) {
            $status = $LASTEXITCODE
            throw 'Corepack 无法准备 pnpm。'
        }
        $env:Path = "$scratch;$env:Path"
    }
    $pnpm = Get-Command pnpm.cmd -ErrorAction SilentlyContinue
    if (-not $pnpm) { throw "找不到 pnpm，请安装 pnpm $expectedPnpm。" }
    $actualPnpm = ((& $pnpm.Source --version) | Select-Object -Last 1).Trim()
    if ($LASTEXITCODE -ne 0 -or $actualPnpm -ne $expectedPnpm) {
        throw "无法启动项目所需的 pnpm $expectedPnpm（当前检测到: $actualPnpm）。"
    }

    # 环境与资源预检
    $mem = Get-MemorySnapshot
    $minFreeCommitGB = 14.0
    if ($env:CODEG_MIN_FREE_COMMIT_GB) {
        $parsed = 0.0
        if ([double]::TryParse($env:CODEG_MIN_FREE_COMMIT_GB, [ref]$parsed) -and $parsed -gt 0) {
            $minFreeCommitGB = $parsed
        }
    }

    $targetDriveName = ([IO.Path]::GetPathRoot($targetDir)).TrimEnd('\').TrimEnd(':')
    $targetDrive = Get-PSDrive -Name $targetDriveName -ErrorAction SilentlyContinue
    $targetFreeGB = if ($targetDrive) { [math]::Round($targetDrive.Free / 1GB, 2) } else { -1 }

    $nsisCmd = Get-Command makensis.exe -ErrorAction SilentlyContinue
    $tauriNsisCache = Join-Path $env:LOCALAPPDATA 'tauri\NSIS\makensis.exe'
    $hasNsis = ($null -ne $nsisCmd) -or (Test-Path -LiteralPath $tauriNsisCache -PathType Leaf)

    $runningCodeg = @(Get-Process -Name codeg, codeg-mcp, codeg-computer-helper -ErrorAction SilentlyContinue)

    Write-Host '================ Codeg 构建预检 ================'
    Write-Host "源码目录     : $source"
    Write-Host "目标目录     : $targetDir"
    Write-Host "安装包输出   : $bundleDir"
    Write-Host "Node / pnpm  : $nodeVersion / pnpm $actualPnpm"
    if ($portableStoreDir) {
        Write-Host "pnpm 缓存库  : $portableStoreDir (优先离线复用)"
    }
    Write-Host "Rust         : $rustcVersion"
    Write-Host "MSVC 链接器  : $(if ($linkerPath) { $linkerPath } else { '未在 PATH 中显式发现（依赖 Rust/VS 自动定位）' })"
    Write-Host "编译模式     : $(if ($optFullOpt) { '完整优化 (opt-level=3)' } else { "低内存模式 (jobs=$($env:CARGO_BUILD_JOBS), opt-level=$($env:CARGO_PROFILE_RELEASE_OPT_LEVEL), cgu=$($env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS), lto=$($env:CARGO_PROFILE_RELEASE_LTO), debug=$($env:CARGO_PROFILE_RELEASE_DEBUG))" })"
    Write-Host "物理内存     : 可用 $($mem.FreePhysGB) GB / 共 $($mem.TotalPhysGB) GB"
    Write-Host "虚拟内存余量 : 可用 $($mem.FreeCommitGB) GB / 上限 $($mem.TotalCommitGB) GB (建议 >= $minFreeCommitGB GB)"
    if ($targetFreeGB -ge 0) {
        Write-Host "构建盘空间   : $($targetDriveName): 剩余 $targetFreeGB GB"
    }
    Write-Host "NSIS 打包器  : $(if ($hasNsis) { '已就绪' } else { '未本地缓存（打包阶段需联网自动从 GitHub 下载 NSIS）' })"
    if ($runningCodeg.Count -gt 0) {
        Write-Host "[提示] 检测到当前有 $($runningCodeg.Count) 个 Codeg 相关进程正在运行，编译完成后安装前请先退出旧版 Codeg。"
    }
    Write-Host '================================================'

    if ($targetFreeGB -ge 0 -and $targetFreeGB -lt 8) {
        Write-Warning "构建目标所在磁盘 $($targetDriveName): 剩余空间不足 8 GB（当前 $targetFreeGB GB），编译或分页文件可能空间不足。"
    }

    $memoryTooLow = $mem.FreeCommitGB -lt $minFreeCommitGB
    if ($memoryTooLow) {
        $topProcs = Get-Process -ErrorAction SilentlyContinue |
            Sort-Object PrivateMemorySize64 -Descending |
            Select-Object -First 6
        Write-Host ''
        Write-Host "[警告] 当前可用虚拟内存仅 $($mem.FreeCommitGB) GB，低于建议阈值 $minFreeCommitGB GB！"
        Write-Host '编译 codeg_lib 的单态化阶段通常需要 10~14 GB 虚拟内存，当前余量极大概率触发 rustc OOM 崩溃。'
        Write-Host '当前私有内存占用最高的进程:'
        foreach ($p in $topProcs) {
            $pmMB = [math]::Round($p.PrivateMemorySize64 / 1MB, 0)
            Write-Host ("  - {0,-22} PID={1,-6} {2,6} MB" -f $p.Name, $p.Id, $pmMB)
        }
        if ($topProcs | Where-Object { $_.Name -eq 'vmmemWSL' }) {
            Write-Host '建议: 先运行 "wsl --shutdown" 释放 WSL 内存，并关闭浏览器/聊天等大内存应用。'
        } else {
            Write-Host '建议: 先关闭浏览器、IDE 等占内存程序，或适当调大 Windows 分页文件上限。'
        }
        Write-Host '如确认要强行尝试，可运行: build-codeg.cmd --force'
        Write-Host ''
    }

    if ($optCheckOnly) {
        if ($memoryTooLow) {
            Write-Host '[预检结束] 工具链可用，但当前虚拟内存余量不足，建议先释放内存后再编译。'
            $status = 2
        } else {
            Write-Host '[预检通过] 工具链与内存条件均满足，可直接运行 build-codeg.cmd 开始打包。'
            $status = 0
        }
    } else {
    if ($memoryTooLow -and -not $optForce) {
        $status = 2
        throw "已提前中止：可用虚拟内存不足（$($mem.FreeCommitGB) GB < $minFreeCommitGB GB）。释放内存后重试，或传 --force 强行编译。"
    }

    # [1/4] 依赖安装
    $modulesMarker = Join-Path $source 'node_modules\.modules.yaml'
    if ($optSkipInstall -and (Test-Path -LiteralPath $modulesMarker -PathType Leaf)) {
        Write-Host '[1/4] 跳过依赖安装 (--skip-install，复用已有 node_modules)'
    } else {
        Write-Host '[1/4] 安装或更新锁定的项目依赖'
        $installArgs = @('install', '--frozen-lockfile', '--prefer-offline')
        if ($portableStoreDir) {
            $installArgs += @('--store-dir', $portableStoreDir)
        }
        & $pnpm.Source @installArgs
        if ($LASTEXITCODE -ne 0) {
            $status = $LASTEXITCODE
            throw '依赖安装失败（如因网络拉取 npmjs 超时，请检查网络或镜像源后重试）。'
        }
    }

    # [2/4] 前端构建（独立进程，结束后释放 Node.js 内存）
    $frontendIndex = Join-Path $source 'out\index.html'
    if ($optSkipFrontend -and (Test-Path -LiteralPath $frontendIndex -PathType Leaf)) {
        Write-Host '[2/4] 跳过前端构建 (--skip-frontend，复用已有 out\)'
    } else {
        Write-Host '[2/4] 构建前端静态产物 (pnpm build)'
        & $pnpm.Source build
        if ($LASTEXITCODE -ne 0) {
            $status = $LASTEXITCODE
            throw "前端构建失败，退出码 $status。"
        }
        if (-not (Test-Path -LiteralPath $frontendIndex -PathType Leaf)) {
            throw '前端构建完成但未找到 out\index.html。'
        }
    }

    # [3/4] 伴生程序构建（独立进程，避免与主 crate 同时争抢内存）
    $binariesDir = Join-Path $source 'src-tauri\binaries'
    $sidecars = @(
        "codeg-mcp-$triple.exe",
        "codeg-computer-helper-$triple.exe",
        "codeg-cli-$triple.exe"
    )
    $sidecarsReady = $true
    foreach ($sc in $sidecars) {
        $scPath = Join-Path $binariesDir $sc
        $scItem = Get-Item -LiteralPath $scPath -ErrorAction SilentlyContinue
        if (-not $scItem -or $scItem.Length -le 0) {
            $sidecarsReady = $false
            break
        }
    }

    if ($optSkipSidecars -and $sidecarsReady) {
        Write-Host '[3/4] 跳过伴生程序编译 (--skip-sidecars，复用已有 src-tauri\binaries\)'
    } else {
        Write-Host '[3/4] 编译并放置伴生程序 (codeg-mcp / codeg-computer-helper / codeg-cli)'
        & $pnpm.Source tauri:prepare-sidecars --target $triple
        if ($LASTEXITCODE -ne 0) {
            $status = $LASTEXITCODE
            throw "伴生程序编译失败，退出码 $status。"
        }
        foreach ($sc in $sidecars) {
            $scPath = Join-Path $binariesDir $sc
            $scItem = Get-Item -LiteralPath $scPath -ErrorAction SilentlyContinue
            if (-not $scItem -or $scItem.Length -le 0) {
                throw "伴生程序产物缺失或为空: $scPath"
            }
        }
    }

    # [4/4] 主程序编译与 NSIS 打包（关闭 beforeBuildCommand，避免重复跑前端和 sidecar）
    $memBeforeTauri = Get-MemorySnapshot
    Write-Host "[4/4] 编译桌面主程序并生成 Windows x64 NSIS 安装包 (当前可用虚拟内存: $($memBeforeTauri.FreeCommitGB) GB)"
    Write-Host "输出目录: $bundleDir"

    $config = Join-Path $scratch 'nsis-local.json'
    $configJson = '{"build":{"beforeBuildCommand":null},"bundle":{"createUpdaterArtifacts":false}}'
    [IO.File]::WriteAllText($config, $configJson, [Text.UTF8Encoding]::new($false))

    $started = [DateTime]::UtcNow.AddSeconds(-2)
    & $pnpm.Source tauri build --target $triple --bundles nsis --config $config
    if ($LASTEXITCODE -ne 0) {
        $status = $LASTEXITCODE
        $memAfterFail = Get-MemorySnapshot
        $oomHint = ''
        if ($memAfterFail.FreeCommitGB -lt 4 -or $status -eq 101 -or $status -eq -1073740791) {
            $oomHint = "`n排查建议: 若上方出现 'memory allocation ... failed' 或 '0xc0000409'，说明 rustc 触发了虚拟内存不足 (OOM)。请先关闭占内存应用 / 执行 wsl --shutdown / 调大分页文件后重试，也可加 --skip-install --skip-frontend --skip-sidecars 直接从第 4 步续编。"
        }
        throw "Codeg 打包失败，退出码 $status。$oomHint"
    }

    $installer = Get-ChildItem -LiteralPath $bundleDir -Filter '*-setup.exe' -File -ErrorAction SilentlyContinue |
        Where-Object { $_.Length -gt 0 -and $_.LastWriteTimeUtc -ge $started } |
        Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1
    if (-not $installer) {
        throw "编译命令已返回成功，但未在 $bundleDir 中找到本次构建生成的 *-setup.exe 安装包。"
    }

    $sizeMB = [math]::Round($installer.Length / 1MB, 2)
    Write-Host ''
    Write-Host "安装包已生成 ($sizeMB MB)。请先退出旧版 Codeg，再双击下面的文件安装:"
    Write-Host $installer.FullName
    $status = 0
    }
    }
} catch {
    [Console]::Error.WriteLine($_.Exception.Message)
    if ($logFile) {
        [Console]::Error.WriteLine("完整日志已保存到: $logFile")
    }
} finally {
    if ($transcriptStarted) {
        try { Stop-Transcript | Out-Null } catch { }
    }
    if ($scratch) {
        $created = Get-Item -LiteralPath $scratch -ErrorAction SilentlyContinue
        if ($created -and $created.Parent.FullName -eq $tempRoot -and
            -not ($created.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            Remove-Item -LiteralPath $created.FullName -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}
exit $status
