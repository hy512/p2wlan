param(
    # Cargo and Flutter must agree on the profile: the daemon and the client
    # compare their embedded build identity at Windows startup and refuse to
    # create the TUN device when the two disagree.
    [ValidateSet("Debug", "Release")]
    [string]$Configuration = "Debug",

    # Interpreter used for the identity helper and the tray_manager patch.
    # Empty means "detect": the Windows launcher (py -3), then python3/python.
    [string]$Python = "",

    # Path to flutter.bat / flutter. Empty means "use the one on PATH".
    [string]$FlutterPath = "",

    [switch]$SkipRustBuild,
    [switch]$SkipFlutterBuild,
    [switch]$DryRun,

    # Extra arguments forwarded to `flutter build windows` (for example
    # -FlutterArgs '--target-platform=windows-x64').
    [string[]]$FlutterArgs = @()
)

$ErrorActionPreference = "Stop"

# scripts/release/package_windows_client.ps1 -> repository root
$repoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$clientDir = Join-Path $repoRoot "apps/flutter_client"
$profile = $Configuration.ToLowerInvariant()
$runnerDir = Join-Path $clientDir "build/windows/x64/runner/$Configuration"
$targetDir = Join-Path $repoRoot "target/$profile"

function Write-Step([string]$message) {
    Write-Host "==> $message"
}

# A running client or daemon keeps the output executable open and the linker
# then fails with a bare LNK1168, so refuse early with an actionable message.
function Assert-OutputNotInUse {
    if ($DryRun) { return }
    $locked = Get-Process -Name "p2wlan_flutter_client", "p2wlan-daemon" -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -and $_.Path.StartsWith($runnerDir, [System.StringComparison]::OrdinalIgnoreCase) }
    if ($locked) {
        $details = ($locked | ForEach-Object { "$($_.ProcessName) (PID $($_.Id))" }) -join ", "
        throw "Close the running client before packaging: $details still uses $runnerDir."
    }
}

function Invoke-Checked([string]$description, [scriptblock]$action) {
    if ($DryRun) {
        Write-Host "    (dry run) $description"
        return
    }
    & $action
    if ($LASTEXITCODE -ne 0) {
        throw "$description failed with exit code $LASTEXITCODE"
    }
}

function Resolve-Python {
    param([string]$Requested)
    if ($Requested) {
        if (-not (Test-Path -LiteralPath $Requested)) {
            throw "Python interpreter not found: $Requested"
        }
        return @{ File = $Requested; Prefix = @() }
    }
    $launcher = Get-Command py -ErrorAction SilentlyContinue
    if ($launcher) {
        return @{ File = $launcher.Source; Prefix = @("-3") }
    }
    foreach ($candidate in @("python3", "python")) {
        $found = Get-Command $candidate -ErrorAction SilentlyContinue
        if ($found) {
            return @{ File = $found.Source; Prefix = @() }
        }
    }
    throw "No Python interpreter found. Pass -Python <path> or install Python 3."
}

Write-Step "Stamping build identity (profile=$profile)"
# The identity helper prints one `--dart-define=KEY=VALUE` per line. The client
# reads these constants at compile time, so a plain `flutter build windows`
# leaves them as "unknown" and the startup probe rejects the pairing.
$pythonInfo = Resolve-Python -Requested $Python
$identityScript = Join-Path $repoRoot "scripts/release/flutter_client_build_identity.py"
if (-not (Test-Path -LiteralPath $identityScript)) {
    throw "Identity helper not found: $identityScript"
}
$identityArgs = @()
$identityArgs += $pythonInfo.Prefix
$identityArgs += $identityScript
$identityArgs += "--$profile"
$identityOutput = & $pythonInfo.File @identityArgs
if ($LASTEXITCODE -ne 0) {
    throw "flutter_client_build_identity.py failed with exit code $LASTEXITCODE"
}

$defines = New-Object System.Collections.Generic.List[string]
$identity = @{}
foreach ($rawLine in $identityOutput) {
    $line = "$rawLine".Trim()
    if (-not $line) { continue }
    if (-not $line.StartsWith("--dart-define=")) {
        throw "Identity helper emitted an unexpected line: $line"
    }
    $pair = $line.Substring("--dart-define=".Length)
    $separator = $pair.IndexOf("=")
    if ($separator -lt 1) {
        throw "Identity helper emitted a malformed define: $line"
    }
    $identity[$pair.Substring(0, $separator)] = $pair.Substring($separator + 1)
    $defines.Add($line)
}
foreach ($required in @(
        "P2WLAN_CLIENT_APP_VERSION",
        "P2WLAN_CLIENT_GIT_COMMIT",
        "P2WLAN_CLIENT_BUILD_ID",
        "P2WLAN_CLIENT_DIRTY",
        "P2WLAN_CLIENT_DIFF_HASH",
        "P2WLAN_CLIENT_PROFILE")) {
    if (-not $identity.ContainsKey($required)) {
        throw "Identity helper did not emit $required"
    }
}
$defines | ForEach-Object { Write-Host "    $_" }

if (-not $SkipRustBuild) {
    Write-Step "Building Rust binaries ($profile)"
    Assert-OutputNotInUse
    # Freeze the identity into the daemon build script. Without this the daemon
    # rescans the working tree, and any file edited between the two builds (or a
    # skipped rebuild) leaves a diff hash the client can never match.
    $env:P2WLAN_SOURCE_GIT_COMMIT = $identity["P2WLAN_CLIENT_GIT_COMMIT"]
    $env:P2WLAN_SOURCE_BUILD_ID = $identity["P2WLAN_CLIENT_BUILD_ID"]
    $env:P2WLAN_SOURCE_DIRTY = $identity["P2WLAN_CLIENT_DIRTY"]
    $env:P2WLAN_SOURCE_DIFF_HASH = $identity["P2WLAN_CLIENT_DIFF_HASH"]
    try {
        Push-Location $repoRoot
        try {
            $cargoArgs = @("build", "-p", "p2wlan-daemon", "-p", "p2wlan-cli")
            if ($Configuration -eq "Release") { $cargoArgs += "--release" }
            Invoke-Checked "cargo build" { cargo @cargoArgs }
        } finally {
            Pop-Location
        }
    } finally {
        Remove-Item Env:P2WLAN_SOURCE_GIT_COMMIT, Env:P2WLAN_SOURCE_BUILD_ID, Env:P2WLAN_SOURCE_DIRTY, Env:P2WLAN_SOURCE_DIFF_HASH -ErrorAction SilentlyContinue
    }
}

if (-not $SkipFlutterBuild) {
    # tray_manager 0.5.3 crashes on its first Windows setIcon call. The patch
    # rewrites the pinned pub-cache source, so it must run before the compiler
    # reads it and after `flutter pub get` resolved the package.
    Write-Step "Patching tray_manager for Windows"
    $patchScript = Join-Path $repoRoot "scripts/release/patch_tray_manager_windows.py"
    $patchArgs = @()
    $patchArgs += $pythonInfo.Prefix
    $patchArgs += $patchScript
    $patchArgs += $clientDir
    Push-Location $clientDir
    try {
        Invoke-Checked "tray_manager patch" { & $pythonInfo.File @patchArgs }
    } finally {
        Pop-Location
    }

    Write-Step "Building Flutter Windows client ($Configuration)"
    Assert-OutputNotInUse
    $flutterExe = $FlutterPath
    if (-not $flutterExe) {
        $flutterCommand = Get-Command flutter -ErrorAction SilentlyContinue
        if (-not $flutterCommand) {
            throw "flutter was not found on PATH. Pass -FlutterPath <...\bin\flutter.bat>."
        }
        $flutterExe = $flutterCommand.Source
    }
    $flutterBuildArgs = @("build", "windows", "--$profile") + $defines.ToArray() + $FlutterArgs
    Push-Location $clientDir
    try {
        Invoke-Checked "flutter build windows" { & $flutterExe @flutterBuildArgs }
    } finally {
        Pop-Location
    }
}

Write-Step "Bundling runtime files into $runnerDir"

function Copy-RuntimeFile([string]$source, [string]$name) {
    if (-not (Test-Path -LiteralPath $source)) {
        throw "Missing $name at $source. Build it first or drop -SkipRustBuild / -SkipFlutterBuild."
    }
    if (-not $DryRun) {
        Copy-Item -LiteralPath $source -Destination (Join-Path $runnerDir $name) -Force
    }
    Write-Host "    $name"
}

Copy-RuntimeFile (Join-Path $targetDir "p2wlan-daemon.exe") "p2wlan-daemon.exe"
Copy-RuntimeFile (Join-Path $targetDir "p2wlan.exe") "p2wlan.exe"
Copy-RuntimeFile (Join-Path $repoRoot "scripts/windows/enable-wol.ps1") "enable-wol.ps1"

# The daemon loads wintun.dll from its own directory. Without it the client's
# permission preflight reports `wintun_missing` and the TUN device cannot be
# created, so a packaged directory is the only supported local test layout.
Write-Step "Bundling Wintun"
$wintunScript = Join-Path $clientDir "scripts/fetch_wintun.ps1"
if ($DryRun) {
    Write-Host "    (dry run) fetch_wintun.ps1 -DestinationDirectory $runnerDir"
} else {
    & $wintunScript -DestinationDirectory $runnerDir -Architecture amd64
    if ($LASTEXITCODE -ne 0) { throw "fetch_wintun.ps1 failed with exit code $LASTEXITCODE" }
}

Write-Step "Bundling MSVC runtime"
$msvcScript = Join-Path $clientDir "scripts/bundle_msvc_runtime.ps1"
if ($DryRun) {
    Write-Host "    (dry run) bundle_msvc_runtime.ps1 -DestinationDirectory $runnerDir"
} else {
    & $msvcScript -DestinationDirectory $runnerDir
    if ($LASTEXITCODE -ne 0) { throw "bundle_msvc_runtime.ps1 failed with exit code $LASTEXITCODE" }
}

if (-not $DryRun) {
    $requiredFiles = @(
        "p2wlan_flutter_client.exe",
        "p2wlan-daemon.exe",
        "p2wlan.exe",
        "enable-wol.ps1",
        "wintun.dll",
        "vcruntime140.dll",
        "vcruntime140_1.dll",
        "msvcp140.dll"
    )
    foreach ($requiredFile in $requiredFiles) {
        $path = Join-Path $runnerDir $requiredFile
        if (-not (Test-Path -LiteralPath $path)) {
            throw "Packaged client directory is missing $requiredFile ($path)"
        }
    }
}

$buildIdLine = $defines | Where-Object { $_.StartsWith("--dart-define=P2WLAN_CLIENT_BUILD_ID=") }
Write-Step "Done"
Write-Host "    output: $runnerDir"
Write-Host "    $buildIdLine"
Write-Host "    Run p2wlan_flutter_client.exe from that directory (as Administrator)."
