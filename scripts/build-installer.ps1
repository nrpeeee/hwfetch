<#
.SYNOPSIS
    Builds the standalone setup program: installer\Output\hwfetch-setup.exe
.DESCRIPTION
    Runs `cargo build --release`, downloads the PawnIO driver installer if it is missing, checks
    its hash and compiles installer\HWFetch.iss with Inno Setup.
.PARAMETER Iscc
    Path of ISCC.exe. By default it is looked up on PATH and in the Inno Setup folders.
#>
[CmdletBinding()]
param([string]$Iscc)

$ErrorActionPreference = 'Stop'

# Keep both values in step with .github/workflows/ci.yml.
$PawnIoVersion = '2.2.0'
$PawnIoSha256 = '1f519a22e47187f70a1379a48ca604981c4fcf694f4e65b734aaa74a9fba3032'
$PawnIoUrl = "https://github.com/namazso/PawnIO.Setup/releases/download/$PawnIoVersion/PawnIO_setup.exe"

$OutputName = 'hwfetch-setup'

function Find-Iscc {
    $command = Get-Command 'ISCC.exe' -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if ($command) { return $command.Source }
    $roots = $env:ProgramFiles, ${env:ProgramFiles(x86)}, "$env:LOCALAPPDATA\Programs"
    foreach ($version in 7, 6) {
        foreach ($root in $roots) {
            $path = "$root\Inno Setup $version\ISCC.exe"
            if (Test-Path -LiteralPath $path) { return $path }
        }
    }
    throw 'ISCC.exe not found. Install Inno Setup (https://jrsoftware.org/isdl.php) or pass -Iscc <path>.'
}

function Assert-PawnIoHash([string]$Path) {
    $hash = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash
    if ($hash -ine $PawnIoSha256) {
        throw "PawnIO_setup.exe hash mismatch: expected $PawnIoSha256, got $hash ($Path)"
    }
}

function Get-PawnIoSetup([string]$Path) {
    if (Test-Path -LiteralPath $Path) {
        Assert-PawnIoHash $Path
        return
    }
    Write-Host "Downloading PawnIO $PawnIoVersion..."
    # The file only gets its real name once it is complete and verified.
    $partial = "$Path.partial"
    try {
        $ProgressPreference = 'SilentlyContinue' # the progress bar slows Windows PowerShell down
        Invoke-WebRequest $PawnIoUrl -OutFile $partial -UseBasicParsing
        Assert-PawnIoHash $partial
        Move-Item -LiteralPath $partial -Destination $Path
    }
    finally {
        if (Test-Path -LiteralPath $partial) { Remove-Item -LiteralPath $partial }
    }
}

Push-Location (Split-Path $PSScriptRoot -Parent)
try {
    if (-not $Iscc) { $Iscc = Find-Iscc }
    Get-PawnIoSetup (Join-Path $PWD 'installer\PawnIO_setup.exe')

    cargo build --release --locked
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed (exit code $LASTEXITCODE)" }

    # `cargo pkgid` ends in "#1.0.0" or "#hwfetch@1.0.0" depending on the checkout folder name.
    $pkgid = cargo pkgid -p hwfetch
    if ($LASTEXITCODE -ne 0) { throw "cargo pkgid failed (exit code $LASTEXITCODE)" }
    $version = $pkgid.Split('#')[-1].Split('@')[-1]

    & $Iscc /Qp "/DAppVer=$version" "/F$OutputName" 'installer\HWFetch.iss'
    if ($LASTEXITCODE -ne 0) { throw "ISCC failed (exit code $LASTEXITCODE)" }

    $setup = Get-Item "installer\Output\$OutputName.exe"
    Write-Host "Built HWFetch $version setup: $($setup.FullName)"
    Write-Host "SHA-256: $((Get-FileHash -LiteralPath $setup.FullName -Algorithm SHA256).Hash.ToLower())"
}
finally {
    Pop-Location
}
