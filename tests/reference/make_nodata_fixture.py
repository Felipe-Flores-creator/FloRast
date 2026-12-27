# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""Crea un par rojo/NIR local con nodata y denominador cero a partir de datos reales.

Uso (Python de QGIS):
    python make_nodata_fixture.py <rojo_url> <nir_url> <dir_salida> col fila ancho alto

- Rojo: COG de GDAL con compresión LZW + predictor 2, teselas de 256.
- NIR:  COG de GDAL con compresión ZSTD + predictor 2, teselas de 512.
- Se conservan escala/desplazamiento y nodata=0 de los originales.
- Zonas: nodata solo en rojo, solo en NIR, en ambos; y una franja con R = N = 1000 DN
  (reflectancias que suman 0 con offset −0.1, es decir, denominador 0).
"""
import os
import sys

from osgeo import gdal

gdal.UseExceptions()


def path(p):
    return "/vsicurl/" + p if p.startswith(("http://", "https://")) else p


def main():
    red_url, nir_url, out_dir = sys.argv[1:4]
    col, row, w, h = (int(v) for v in sys.argv[4:8])
    os.makedirs(out_dir, exist_ok=True)
    for name, url, comp, block in (("red", red_url, "LZW", 256), ("nir", nir_url, "ZSTD", 512)):
        src = gdal.Open(path(url))
        band = src.GetRasterBand(1)
        a = band.ReadAsArray(col, row, w, h)
        if name == "red":
            a[100:300, 200:600] = 0          # nodata solo en rojo
            a[600:700, :] = 0                # franja nodata en rojo (cruza con NIR)
        else:
            a[400:520, 700:1100] = 0         # nodata solo en NIR
            a[650:750, 300:900] = 0          # se solapa con la franja roja
        a[900:950, :] = 1000                 # R = N = 1000 → denominador 0
        mem = gdal.GetDriverByName("MEM").Create("", w, h, 1, band.DataType)
        gt = src.GetGeoTransform()
        mem.SetGeoTransform((gt[0] + col * gt[1], gt[1], 0, gt[3] + row * gt[5], 0, gt[5]))
        mem.SetProjection(src.GetProjection())
        mb = mem.GetRasterBand(1)
        mb.WriteArray(a)
        mb.SetNoDataValue(0)
        mb.SetScale(band.GetScale() or 1.0)
        mb.SetOffset(band.GetOffset() or 0.0)
        out = os.path.join(out_dir, f"{name}.tif")
        gdal.GetDriverByName("COG").CreateCopy(
            out, mem, options=[f"COMPRESS={comp}", "PREDICTOR=2", f"BLOCKSIZE={block}", "OVERVIEWS=NONE"]
        )
        print(f"{out}: {comp}, teselas {block}, ceros={(a == 0).sum()}")


if __name__ == "__main__":
    main()
