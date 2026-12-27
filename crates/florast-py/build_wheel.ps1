# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
# Construye la wheel de FloRast (abi3, Python >= 3.10) con el trabajador del
# modo aislado incluido.
# Uso: .\crates\florast-py\build_wheel.ps1 -Maturin <maturin.exe> -Python <python.exe> -Out <carpeta>
param(
    [Parameter(Mandatory = $true)][string]$Maturin,
    [Parameter(Mandatory = $true)][string]$Python,
    [Parameter(Mandatory = $true)][string]$Out
)
# "Continue": en PowerShell 5.1, "Stop" convierte los avisos de cargo (stderr) en errores.
$ErrorActionPreference = "Continue"
$root = Resolve-Path "$PSScriptRoot\..\.."
# Una ruta relativa vale desde la carpeta de quien llama, no desde la del crate
# (abajo se cambia de carpeta para maturin).
$Out = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out)
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
& cargo build --release -q -p florast-worker --manifest-path "$root\Cargo.toml"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
$bin = "$PSScriptRoot\python\florast\bin"
New-Item -ItemType Directory -Force $bin | Out-Null
Copy-Item "$root\target\release\florast-worker.exe" $bin -Force
Push-Location $PSScriptRoot
try {
    & $Maturin build --release -q -i $Python -o $Out
    exit $LASTEXITCODE
} finally {
    Pop-Location
}
