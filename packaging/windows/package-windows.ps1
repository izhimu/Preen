param([string]$Tag, [switch]$Headless)
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "invoke-cli.ps1")
Push-Location (Join-Path $PSScriptRoot "../..")
try {
    $pkg = cargo pkgid --locked
    if ($LASTEXITCODE -ne 0) { throw "Cannot read package version" }
    $version = ($pkg -split "@")[-1]
    if ($Tag -and $Tag -ne "v$version") {
        throw "Release version mismatch"
    }
    $build = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { "target" }
    $previousFlags = $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS
    if ($Headless) {
        try {
            $env:PREEN_RELEASE_BUILD = "headless"
            $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS = "$previousFlags -Ctarget-feature=+crt-static".Trim()
            cargo build --release --locked --no-default-features --bin preen --target-dir $build --target x86_64-pc-windows-msvc
            if ($LASTEXITCODE -ne 0) { throw "Cargo headless build failed" }
        } finally {
            Remove-Item Env:\PREEN_RELEASE_BUILD -ErrorAction SilentlyContinue
            $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS = $previousFlags
        }
        $binary = (Resolve-Path "$build/x86_64-pc-windows-msvc/release/preen.exe").Path
        $actual = Invoke-PreenCli -FilePath $binary -Arguments @("--version")
        if ($actual -ne "Preen $version") { throw "Executable version mismatch: $actual" }
        New-Item -ItemType Directory -Force target/dist | Out-Null
        $prefix = "target/dist/preen-$version-windows-x86_64"
        $stage = New-Item -ItemType Directory (Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString()))
        try {
            New-Item -ItemType Directory "$stage/skills/preen" | Out-Null
            Copy-Item $binary "$stage/preen.exe"
            Copy-Item skills/preen/SKILL.md "$stage/skills/preen/"
            Compress-Archive -Path "$stage/*" -DestinationPath "$prefix-headless.zip" -Force
        } finally {
            Remove-Item -LiteralPath $stage.FullName -Recurse -Force
        }
        exit 0
    }

    try {
        $env:PREEN_RELEASE_BUILD = "1"
        $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS = "$previousFlags -Ctarget-feature=+crt-static".Trim()
        cargo build --release --locked --bin preen --target-dir $build --target x86_64-pc-windows-msvc
        if ($LASTEXITCODE -ne 0) { throw "Cargo build failed" }
    } finally {
        Remove-Item Env:\PREEN_RELEASE_BUILD -ErrorAction SilentlyContinue
        $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS = $previousFlags
    }
    $binary = (Resolve-Path "$build/x86_64-pc-windows-msvc/release/preen.exe").Path
    $actual = Invoke-PreenCli -FilePath $binary -Arguments @("--version")
    if ($actual -ne "Preen $version") { throw "Executable version mismatch: $actual" }
    New-Item -ItemType Directory -Force target/dist | Out-Null
    $prefix = "target/dist/preen-$version-windows-x86_64"
    wix build -arch x64 -d "Version=$version" -d "Binary=$binary" packaging/windows/preen.wxs -pdbtype none -o "$prefix.msi"
    if ($LASTEXITCODE -ne 0) { throw "WiX MSI build failed" }

    wix build -arch x64 -ext WixToolset.Bal.wixext/4.0.6 -d "Version=$version" -d "Msi=$prefix.msi" packaging/windows/setup.wxs -pdbtype none -o "$prefix-Setup.exe"
    if ($LASTEXITCODE -ne 0) { throw "WiX Setup.exe build failed" }

    $stage = New-Item -ItemType Directory (Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString()))
    try {
        New-Item -ItemType Directory "$stage/skills/preen", "$stage/licenses" | Out-Null
        Copy-Item $binary "$stage/preen.exe"
        Copy-Item skills/preen/SKILL.md "$stage/skills/preen/"
        Copy-Item licenses/gpui-input-APACHE-2.0.txt "$stage/licenses/"
        Compress-Archive -Path "$stage/*" -DestinationPath "$prefix-portable.zip" -Force
    } finally {
        Remove-Item -LiteralPath $stage.FullName -Recurse -Force
    }
} finally {
    Pop-Location
}
