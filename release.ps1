<#
.SYNOPSIS
    Publish a new Snapline version. Installed copies pick it up on their own
    (they check GitHub at startup and every 6 hours) and swap it in the next
    time no snip or editor window is open.

.EXAMPLE
    .\release.ps1 0.2.0
    .\release.ps1 0.2.0 -Notes "Faster editor, new blur tool"

.NOTES
    Needs: a clean git tree, cargo, and the GitHub CLI (gh) signed in.
    Steps: bump Cargo.toml, test, build, commit, tag, push, create the GitHub
    release with:
      Snapline-Setup.exe   what people download; opening it shows the installer
      snapline.exe         what installed copies update to (same bytes)
      snapline.exe.sha256  the updater refuses a download that doesn't match
#>
param(
    [Parameter(Mandatory)][ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version,
    [string]$Notes
)
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

function Invoke-Step([string]$What, [scriptblock]$Cmd) {
    Write-Host "==> $What" -ForegroundColor Cyan
    # Native tools report progress on stderr; success is judged by the exit
    # code, so stderr must not count as an error (Windows PowerShell 5.1).
    $ErrorActionPreference = "Continue"
    & $Cmd
    if ($LASTEXITCODE) { throw "$What failed (exit $LASTEXITCODE)" }
}

$tag = "v$Version"
if (git status --porcelain) { throw "The working tree has uncommitted changes; commit or stash them first." }
if (git tag --list $tag) { throw "$tag already exists." }
$current = (Select-String -Path Cargo.toml -Pattern '^version = "([^"]+)"').Matches[0].Groups[1].Value
if ([version]$Version -le [version]$current) { throw "$Version is not newer than the current $current." }

# Bump the package version (the only top-level `version = ` line), keeping UTF-8 without BOM.
$toml = [IO.File]::ReadAllText("$PSScriptRoot\Cargo.toml")
$toml = [regex]::new('(?m)^version = "[^"]+"').Replace($toml, "version = `"$Version`"", 1)
[IO.File]::WriteAllText("$PSScriptRoot\Cargo.toml", $toml, [Text.UTF8Encoding]::new($false))

Invoke-Step "Test" { cargo test --release --lib }
Invoke-Step "Build" { cargo build --release }

New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item target\release\snapline.exe dist\snapline.exe -Force
$hash = (Get-FileHash dist\snapline.exe -Algorithm SHA256).Hash.ToLower()
[IO.File]::WriteAllText("$PSScriptRoot\dist\snapline.exe.sha256", "$hash  snapline.exe`n")
Copy-Item dist\snapline.exe dist\Snapline-Setup.exe -Force

Invoke-Step "Commit" { git add Cargo.toml Cargo.lock; git commit -m "Release $tag" }
Invoke-Step "Tag" { git tag -a $tag -m "Snapline $Version" }
Invoke-Step "Push" { git push origin HEAD $tag }

$notesArgs = if ($Notes) { @("--notes", $Notes) } else { @("--generate-notes") }
$assets = @("dist\Snapline-Setup.exe", "dist\snapline.exe", "dist\snapline.exe.sha256")
try {
    Invoke-Step "GitHub release" { gh release create $tag @assets --title "Snapline $Version" @notesArgs }
} catch {
    # Everything before this is done and pushed; only the release is missing.
    Write-Host "The tag is pushed but the GitHub release wasn't created. Run just that step again:" -ForegroundColor Yellow
    Write-Host "  gh release create $tag $($assets -join ' ') --title `"Snapline $Version`" $($notesArgs -join ' ')"
    throw
}
Write-Host "Released $tag. Installed copies will update within 6 hours (or right away via Settings > Check for updates)." -ForegroundColor Green
