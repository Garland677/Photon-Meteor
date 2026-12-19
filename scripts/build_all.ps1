param(
    [switch]$SkipTests
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot
Set-Location $Root

$TotalSw = [System.Diagnostics.Stopwatch]::StartNew()
$Timings = @()

function Invoke-TimedStep([string]$Name, [scriptblock]$Block) {
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    Write-Host "=== $Name ==="
    & $Block
    $sw.Stop()
    $script:Timings += [PSCustomObject]@{ Step = $Name; Seconds = [Math]::Round($sw.Elapsed.TotalSeconds, 2) }
}

# Process-scoped environment setup (does not touch Windows registry)
$CargoBin = Join-Path $env:USERPROFILE ".cargo\bin"
$FlutterBin = Join-Path $env:USERPROFILE "src\flutter\bin"
$AndroidSdk = if ($env:ANDROID_HOME) { $env:ANDROID_HOME } else { Join-Path $env:LOCALAPPDATA "Android\Sdk" }

if (Test-Path $CargoBin) { $env:PATH = "$CargoBin;$env:PATH" }
if (Test-Path $FlutterBin) { $env:PATH = "$FlutterBin;$env:PATH" }
if (-not $env:ANDROID_HOME -and (Test-Path $AndroidSdk)) { $env:ANDROID_HOME = $AndroidSdk }
if (-not $env:ANDROID_NDK_HOME) {
    $PreferredNdk = Join-Path $AndroidSdk "ndk\28.2.13676358"
    if (Test-Path $PreferredNdk) {
        $env:ANDROID_NDK_HOME = $PreferredNdk
    } else {
        $NdkRoot = Join-Path $AndroidSdk "ndk"
        if (Test-Path $NdkRoot) {
            $LatestNdk = Get-ChildItem -Path $NdkRoot -Directory | Sort-Object Name -Descending | Select-Object -First 1
            if ($LatestNdk) {
                $env:ANDROID_NDK_HOME = $LatestNdk.FullName
            }
        }
    }
}

function Assert-LastExit($StepName) {
    if ($LASTEXITCODE -ne 0) {
        throw "Step failed ($LASTEXITCODE): $StepName"
    }
}

# Snapshot clean process environment before loading MSVC so Flutter Windows CMake/MSBuild
# is never polluted by vcvars64.bat locale/PATH variables (prevents flutter_assemble UTF-8/GBK crash).
$CleanEnv = @{}
foreach ($entry in [Environment]::GetEnvironmentVariables("Process").GetEnumerator()) {
    $CleanEnv[$entry.Key] = $entry.Value
}

function Restore-CleanEnv {
    $currentKeys = @([Environment]::GetEnvironmentVariables("Process").Keys)
    foreach ($k in $currentKeys) {
        if (-not $CleanEnv.ContainsKey($k)) {
            [Environment]::SetEnvironmentVariable($k, $null, "Process")
        }
    }
    foreach ($kv in $CleanEnv.GetEnumerator()) {
        [Environment]::SetEnvironmentVariable($kv.Key, $kv.Value, "Process")
    }
}

# Ensure Visual Studio MSVC environment is loaded ONLY for Rust builds (steps 1-3)
$LoadedMsvcEnv = $false
if (-not (Get-Command link.exe -ErrorAction SilentlyContinue)) {
    $vcvars = $null
    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    if (Test-Path $vswhere) {
        $vsPath = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath 2>$null | Select-Object -First 1
        if ($vsPath) {
            $candidate = Join-Path $vsPath "VC\Auxiliary\Build\vcvars64.bat"
            if (Test-Path $candidate) { $vcvars = $candidate }
        }
    }
    if (-not $vcvars) {
        $vcvars = Get-ChildItem -Path `
            "C:\Program Files\Microsoft Visual Studio\*\*\VC\Auxiliary\Build\vcvars64.bat", `
            "C:\Program Files (x86)\Microsoft Visual Studio\*\*\VC\Auxiliary\Build\vcvars64.bat" `
            -ErrorAction SilentlyContinue | Sort-Object FullName -Descending | Select-Object -First 1 -ExpandProperty FullName
    }
    if ($vcvars -and (Test-Path $vcvars)) {
        $vcDir = Split-Path (Split-Path (Split-Path $vcvars -Parent) -Parent) -Parent
        $msvcRoot = Join-Path $vcDir "VC\Tools\MSVC"
        $vcvarsArgs = ""
        if (Test-Path $msvcRoot) {
            $latestMsvc = Get-ChildItem -Path $msvcRoot -Directory -ErrorAction SilentlyContinue |
                Where-Object { Test-Path (Join-Path $_.FullName "bin\Hostx64\x64\link.exe") } |
                Sort-Object Name -Descending | Select-Object -First 1
            if ($latestMsvc) {
                $vcvarsArgs = " -vcvars_ver=$($latestMsvc.Name)"
            }
        }
        Write-Host "[Env] Loading MSVC x64 environment from $vcvars$vcvarsArgs"
        # Run vcvars64.bat with a minimal PATH/INCLUDE/LIB so cmd.exe never hits its
        # 8191-char "input line is too long" limit when the parent PowerShell PATH is long.
        $origPath = $env:PATH
        $origInclude = $env:INCLUDE
        $origLib = $env:LIB
        $origLibPath = $env:LIBPATH
        $minimalSysPath = "$env:SystemRoot\System32;$env:SystemRoot;$env:SystemRoot\System32\Wbem"
        try {
            $env:PATH = $minimalSysPath
            $env:INCLUDE = $null
            $env:LIB = $null
            $env:LIBPATH = $null
            $envDump = cmd /c "`"$vcvars`"$vcvarsArgs >nul && set"
        }
        finally {
            $env:PATH = $origPath
            $env:INCLUDE = $origInclude
            $env:LIB = $origLib
            $env:LIBPATH = $origLibPath
        }
        $msvcPath = $null
        foreach ($line in $envDump) {
            if ($line -match '^([^=]+)=(.*)$') {
                $k = $matches[1]
                $v = $matches[2]
                if ($k -ieq "PATH") {
                    $msvcPath = $v
                } else {
                    [Environment]::SetEnvironmentVariable($k, $v, "Process")
                }
            }
        }
        if ($msvcPath) {
            $seen = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::OrdinalIgnoreCase)
            $merged = New-Object 'System.Collections.Generic.List[string]'
            foreach ($seg in (($msvcPath -split ';') + ($origPath -split ';'))) {
                $trimmed = $seg.Trim()
                if ($trimmed -and $seen.Add($trimmed)) {
                    $merged.Add($trimmed)
                }
            }
            $env:PATH = ($merged -join ';')
        }
        $LoadedMsvcEnv = $true
    }
}

try {
    if (-not $SkipTests) {
        Invoke-TimedStep "[1/6] Running Rust workspace unit tests" {
            $env:RUST_MIN_STACK = "16777216"
            cargo test --manifest-path (Join-Path $Root "rust\Cargo.toml") -p photon_core -p photon_ffi
            Assert-LastExit "cargo test (core/ffi)"
            cargo test --manifest-path (Join-Path $Root "rust\Cargo.toml") -p photon_gpu -- --test-threads=1
            Assert-LastExit "cargo test (gpu)"
        }
    }

    $JniLibsDir = Join-Path $Root "app\android\app\src\main\jniLibs"
    Push-Location (Join-Path $Root "rust")
    try {
        Invoke-TimedStep "[2/6] Building Rust photon_ffi for Android (arm64-v8a)" {
            cargo ndk -t arm64-v8a -o $JniLibsDir build --release -p photon_ffi
            Assert-LastExit "cargo ndk"
        }

        Invoke-TimedStep "[3/6] Building Rust photon_ffi for Windows (x64 Release)" {
            cargo build --release -p photon_ffi
            Assert-LastExit "cargo build windows release"
        }
    }
    finally {
        Pop-Location
    }
}
finally {
    if ($LoadedMsvcEnv) {
        Write-Host "[Env] Restoring clean process environment for Flutter builds"
        Restore-CleanEnv
    }
}

Push-Location (Join-Path $Root "app")
try {
    Invoke-TimedStep "[4/6] Running Flutter pub get & tests" {
        flutter pub get --offline
        if ($LASTEXITCODE -ne 0) {
            flutter pub get
        }
        Assert-LastExit "flutter pub get"
        if (-not $SkipTests) {
            flutter test
            Assert-LastExit "flutter test"
        }
    }

    Invoke-TimedStep "[5/6] Building Android Release APK" {
        flutter build apk --release
        Assert-LastExit "flutter build apk --release"
    }

    Invoke-TimedStep "[6/6] Building Windows Release" {
        flutter build windows --release
        Assert-LastExit "flutter build windows --release"
    }
}
finally {
    Pop-Location
}

$TotalSw.Stop()

$Artifacts = @(
    (Join-Path $Root "app\build\app\outputs\flutter-apk\app-release.apk"),
    (Join-Path $Root "app\build\windows\x64\runner\Release\photon_meteor.exe"),
    (Join-Path $Root "app\build\windows\x64\runner\Release\photon_ffi.dll")
)

Write-Host "=== Build Artifacts Summary ==="
foreach ($item in $Artifacts) {
    if (-not (Test-Path $item)) {
        throw "Missing expected build artifact: $item"
    }
    $info = Get-Item $item
    $sizeMb = [Math]::Round($info.Length / 1MB, 2)
    Write-Host ("  [OK] {0} ({1} MB)" -f $item, $sizeMb)
}


Write-Host "=== Build Timings Summary ==="
foreach ($t in $Timings) {
    Write-Host ("  {0,-58} {1,6}s" -f $t.Step, $t.Seconds)
}
Write-Host ("  Total elapsed: {0}s" -f [Math]::Round($TotalSw.Elapsed.TotalSeconds, 2))
Write-Host "All 2 targets built successfully."
