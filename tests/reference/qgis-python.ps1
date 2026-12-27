# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
# Ejecuta un script con el Python de QGIS (GDAL + NumPy) en Windows.
# Uso: .\tests\reference\qgis-python.ps1 script.py args...
param([Parameter(ValueFromRemainingArguments = $true)][string[]]$Rest)
$qgis = if ($env:FLORAST_QGIS) { $env:FLORAST_QGIS } else { "C:\Program Files\QGIS 4.4.0" }
$env:PROJ_DATA = "$qgis\share\proj"
$env:GDAL_DATA = "$qgis\apps\gdal\share\gdal"
$env:PATH = "$qgis\bin;$qgis\apps\qgis\bin;$env:PATH"
[Console]::OutputEncoding = [Text.Encoding]::UTF8
& "$qgis\apps\Python312\python.exe" -I -X utf8 @Rest
exit $LASTEXITCODE
