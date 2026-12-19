param(
    [string]$Version = "",
    [ValidateSet("all", "android", "windows")]
    [string]$Target = "all",
    [switch]$SkipBuild,
    [switch]$SkipTests,
    [switch]$AllowDebugReleaseSigning
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot
Set-Location $Root

if ([string]::IsNullOrWhiteSpace($Version)) {
    $PubspecPath = Join-Path $Root "app\pubspec.yaml"
    if (-not (Test-Path $PubspecPath)) {
        throw "app/pubspec.yaml not found and -Version was not provided."
    }
    $pubspecRaw = Get-Content -Path $PubspecPath -Raw
    if ($pubspecRaw -match '(?m)^version:\s*([0-9]+\.[0-9]+\.[0-9]+)') {
        $Version = $matches[1]
    } else {
        throw "Could not parse 'version: x.y.z' from app/pubspec.yaml. Pass -Version explicitly."
    }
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

function Assert-CommandExists([string]$Name, [string]$Hint) {
    if (-not (Get-Command $Name -ErrorAction SilentlyContinue)) {
        throw "Required tool '$Name' was not found in PATH. $Hint"
    }
}

function Ensure-MsvcEnv {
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
            Write-Host "[Env] Loading MSVC x64 environment from $vcvars"
            $envDump = cmd /c "`"$vcvars`" >nul && set"
            foreach ($line in $envDump) {
                if ($line -match '^([^=]+)=(.*)$') {
                    [Environment]::SetEnvironmentVariable($matches[1], $matches[2], "Process")
                }
            }
        }
    }
}

function Assert-LastExit([string]$StepName) {
    if ($LASTEXITCODE -ne 0) {
        throw "Step failed ($LASTEXITCODE): $StepName"
    }
}

if (-not $SkipBuild) {
    Assert-CommandExists "cargo" "Install Rust from https://rustup.rs"
    Assert-CommandExists "flutter" "Install Flutter SDK and add flutter/bin to PATH"
    Ensure-MsvcEnv

    $BuildAndroid = ($Target -eq "all" -or $Target -eq "android")
    $BuildWindows = ($Target -eq "all" -or $Target -eq "windows")

    if ($BuildAndroid) {
        $KeyProps = Join-Path $Root "app\android\key.properties"
        if (-not (Test-Path $KeyProps)) {
            if ($AllowDebugReleaseSigning) {
                Write-Warning "app/android/key.properties not found. Using debug signing for self-built APK."
                $env:ORG_GRADLE_PROJECT_allowDebugReleaseSigning = "true"
            } else {
                throw "Missing app/android/key.properties. Copy app/android/key.properties.example to app/android/key.properties or pass -AllowDebugReleaseSigning."
            }
        }
        if (-not $env:ANDROID_NDK_HOME -or -not (Test-Path $env:ANDROID_NDK_HOME)) {
            throw "ANDROID_NDK_HOME is not configured and no NDK was found under $AndroidSdk\ndk."
        }
    }

    if (-not $SkipTests) {
        Write-Host "=== Running Rust workspace unit tests ==="
        $env:RUST_MIN_STACK = "16777216"
        cargo test --manifest-path (Join-Path $Root "rust\Cargo.toml") -p photon_core -p photon_ffi
        Assert-LastExit "cargo test (core/ffi)"
        cargo test --manifest-path (Join-Path $Root "rust\Cargo.toml") -p photon_gpu -- --test-threads=1
        Assert-LastExit "cargo test (gpu)"
    }

    Push-Location (Join-Path $Root "rust")
    try {
        if ($BuildAndroid) {
            Write-Host "=== Building Rust photon_ffi for Android (arm64-v8a) ==="
            $JniLibsDir = Join-Path $Root "app\android\app\src\main\jniLibs"
            cargo ndk -t arm64-v8a -o $JniLibsDir build --release -p photon_ffi
            Assert-LastExit "cargo ndk"
        }
        if ($BuildWindows) {
            Write-Host "=== Building Rust photon_ffi for Windows (x64 Release) ==="
            cargo build --release -p photon_ffi
            Assert-LastExit "cargo build windows release"
        }
    }
    finally {
        Pop-Location
    }

    Push-Location (Join-Path $Root "app")
    try {
        Write-Host "=== Running Flutter pub get ==="
        flutter pub get --offline
        if ($LASTEXITCODE -ne 0) {
            flutter pub get
        }
        Assert-LastExit "flutter pub get"

        if (-not $SkipTests) {
            Write-Host "=== Running Flutter widget tests ==="
            flutter test
            Assert-LastExit "flutter test"
        }

        if ($BuildAndroid) {
            Write-Host "=== Building Android Release APK ==="
            flutter build apk --release
            Assert-LastExit "flutter build apk --release"
        }

        if ($BuildWindows) {
            Write-Host "=== Building Windows x64 Release ==="
            flutter build windows --release
            Assert-LastExit "flutter build windows --release"
        }
    }
    finally {
        Pop-Location
    }
}

$DistDir = Join-Path $Root "dist\v$Version"
New-Item -ItemType Directory -Force -Path $DistDir | Out-Null

$PackagedFiles = @()

if ($Target -eq "all" -or $Target -eq "android") {
    $SrcApk = Join-Path $Root "app\build\app\outputs\flutter-apk\app-release.apk"
    if (-not (Test-Path $SrcApk)) {
        throw "Missing Android Release APK at: $SrcApk"
    }
    $ApkName = "Photon-Meteor-v$Version-android-arm64.apk"
    $DstApk = Join-Path $DistDir $ApkName
    Copy-Item -Path $SrcApk -Destination $DstApk -Force
    $PackagedFiles += $DstApk
}

if ($Target -eq "all" -or $Target -eq "windows") {
    $WinReleaseDir = Join-Path $Root "app\build\windows\x64\runner\Release"
    $WinExe = Join-Path $WinReleaseDir "photon_meteor.exe"
    $WinDll = Join-Path $WinReleaseDir "photon_ffi.dll"
    if (-not (Test-Path $WinExe) -or -not (Test-Path $WinDll)) {
        throw "Missing Windows Release binaries under: $WinReleaseDir"
    }

    $StageFolderName = "Photon-Meteor-v$Version-windows-x64"
    $StageDir = Join-Path $DistDir $StageFolderName
    if (Test-Path $StageDir) {
        Remove-Item -Path $StageDir -Recurse -Force
    }
    New-Item -ItemType Directory -Force -Path $StageDir | Out-Null
    Copy-Item -Path (Join-Path $WinReleaseDir "*") -Destination $StageDir -Recurse -Force

    $ZipName = "$StageFolderName.zip"
    $DstZip = Join-Path $DistDir $ZipName
    if (Test-Path $DstZip) {
        Remove-Item -Path $DstZip -Force
    }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [System.IO.Compression.ZipFile]::CreateFromDirectory(
        $StageDir,
        $DstZip,
        [System.IO.Compression.CompressionLevel]::Optimal,
        $true
    )
    Remove-Item -Path $StageDir -Recurse -Force
    $PackagedFiles += $DstZip
}

$ChecksumLines = @()
foreach ($file in $PackagedFiles) {
    $hash = (Get-FileHash -Path $file -Algorithm SHA256).Hash.ToLowerInvariant()
    $leaf = Split-Path -Leaf $file
    $ChecksumLines += "$hash  $leaf"
}
$ChecksumPath = Join-Path $DistDir "SHA256SUMS.txt"
[System.IO.File]::WriteAllLines($ChecksumPath, $ChecksumLines, [System.Text.UTF8Encoding]::new($false))

Write-Host "=== Release Packaging Complete ($DistDir) ==="
foreach ($file in $PackagedFiles) {
    $sizeMb = [Math]::Round((Get-Item $file).Length / 1MB, 2)
    Write-Host ("  [OK] {0} ({1} MB)" -f (Split-Path -Leaf $file), $sizeMb)
}
Write-Host ("  [OK] SHA256SUMS.txt")
Get-Content $ChecksumPath | ForEach-Object { Write-Host "       $_" }
