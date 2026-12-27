# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: GPL-2.0-or-later
# Ejecuta qgis\tests\test_qgis.py con el Python y las bibliotecas de QGIS
# (Windows). Uso: .\qgis\tests\run.ps1 <carpeta_con_florast> <capa.tif> <prueba> [opciones]
param([Parameter(ValueFromRemainingArguments = $true)][string[]]$Rest)
$qgis = if ($env:FLORAST_QGIS) { $env:FLORAST_QGIS } else { "C:\Program Files\QGIS 4.4.0" }
$env:FLORAST_QGIS = $qgis
$env:PROJ_DATA = "$qgis\share\proj"
$env:GDAL_DATA = "$qgis\apps\gdal\share\gdal"
$env:QT_PLUGIN_PATH = "$qgis\apps\qgis\qtplugins;$qgis\apps\qt6\plugins"
$env:PATH = "$qgis\bin;$qgis\apps\qgis\bin;$qgis\apps\qt6\bin;$env:PATH"
[Console]::OutputEncoding = [Text.Encoding]::UTF8
& "$qgis\apps\Python312\python.exe" -I -X utf8 "$PSScriptRoot\test_qgis.py" @Rest
exit $LASTEXITCODE
