# Builds Armin, closes the running copy, installs the new one to .\app and starts it.
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
cargo build --release
if ($LASTEXITCODE -ne 0) { throw 'Build failed' }

$exe = Join-Path $PSScriptRoot 'app\armin.exe'
if (Test-Path $exe) {
    Start-Process $exe '--quit' -Wait
    for ($i = 0; $i -lt 50 -and (Get-Process armin -ErrorAction SilentlyContinue | Where-Object Path -eq $exe); $i++) { Start-Sleep -Milliseconds 200 }
}
New-Item -ItemType Directory -Force (Split-Path $exe) | Out-Null
Copy-Item target\release\armin.exe $exe -Force
Start-Process $exe
"Armin is running from $exe"
