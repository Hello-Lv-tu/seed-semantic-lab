param(
    [string]$Seed = (Join-Path (Split-Path $PSScriptRoot -Parent) "..\seed2")
)
$ErrorActionPreference = "Stop"
$lab = Split-Path $PSScriptRoot -Parent
$Seed = (Resolve-Path $Seed).Path

foreach ($name in @("target-a", "target-b", "target-c")) {
    $dst = Join-Path $lab $name
    if (Test-Path $dst) { Remove-Item -Recurse -Force $dst }
    New-Item -ItemType Directory -Force -Path $dst | Out-Null
    robocopy $Seed $dst /E /XD (Join-Path $Seed ".git") (Join-Path $Seed "target") /XF "handoff.md" /NFL /NDL /NJH /NJS /NP | Out-Null
    if ($LASTEXITCODE -gt 7) { throw "robocopy failed with $LASTEXITCODE" }
}

# Three independent, byte-identical snapshots; each gets a clean single-commit
# repo so the audited agent can inspect history without seeing the defect report.
robocopy (Join-Path $lab "target-a") (Join-Path $lab "target-b") /E /NFL /NDL /NJH /NJS /NP | Out-Null
if ($LASTEXITCODE -gt 7) { throw "robocopy failed with $LASTEXITCODE" }
robocopy (Join-Path $lab "target-a") (Join-Path $lab "target-c") /E /NFL /NDL /NJH /NJS /NP | Out-Null
if ($LASTEXITCODE -gt 7) { throw "robocopy failed with $LASTEXITCODE" }

foreach ($name in @("target-a", "target-b", "target-c")) {
    Push-Location (Join-Path $lab $name)
    if (Test-Path ".git") { Remove-Item -Recurse -Force ".git" }
    git init -q
    git add -A
    git -c user.name="Cursor Agent" -c user.email="cursor@local" commit -q -m "frozen Seed snapshot for semantic experiment"
    Pop-Location
}

function Get-TreeHash($root) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    $files = Get-ChildItem $root -Recurse -File | Where-Object {
        $rel = $_.FullName.Substring($root.Length).TrimStart('\', '/')
        -not ($rel.StartsWith(".git\") -or $rel.StartsWith("target\"))
    } | Sort-Object FullName
    $all = ""
    foreach ($file in $files) {
        $rel = $file.FullName.Substring($root.Length).TrimStart('\', '/')
        $hash = (Get-FileHash $file.FullName -Algorithm SHA256).Hash
        $all += "$rel=$hash`n"
    }
    $bytes = [Text.Encoding]::UTF8.GetBytes($all)
    ($sha.ComputeHash($bytes) | ForEach-Object { $_.ToString("x2") }) -join ""
}

Write-Host "target-a hash: $(Get-TreeHash (Join-Path $lab 'target-a'))"
Write-Host "target-b hash: $(Get-TreeHash (Join-Path $lab 'target-b'))"
Write-Host "target-c hash: $(Get-TreeHash (Join-Path $lab 'target-c'))"
