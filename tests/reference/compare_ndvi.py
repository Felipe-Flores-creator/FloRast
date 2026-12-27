# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""Verificación de NDVI de FloRast contra NumPy/GDAL (Fase 1).

Uso (con el Python de QGIS, que trae GDAL y NumPy):
    python compare_ndvi.py <rojo> <nir> <salida_florast.tif> [col fila ancho alto]

Comprueba:
  1. validate_cloud_optimized_geotiff de GDAL: sin errores.
  2. Georreferencia (geotransform, CRS, tamaño) igual a la ventana de entrada.
  3. NDVI: máscara de nodata (NaN) idéntica; diferencia máxima en f32 informada
     y comparada con la tolerancia explícita TOL.
Sale con código 0 solo si todo pasa.
"""
import sys

import numpy as np
from osgeo import gdal, osr
from osgeo_utils.samples import validate_cloud_optimized_geotiff as vcog

gdal.UseExceptions()
TOL = 1e-6  # tolerancia absoluta en NDVI (f32); se espera 0 (mismas operaciones en f64)


def path(p):
    return "/vsicurl/" + p if p.startswith(("http://", "https://")) else p


def read(ds, win):
    b = ds.GetRasterBand(1)
    a = b.ReadAsArray(*win).astype(np.float64)
    return a, b.GetNoDataValue(), b.GetScale() or 1.0, b.GetOffset() or 0.0


def main():
    red_p, nir_p, out_p = sys.argv[1:4]
    red_ds, nir_ds = gdal.Open(path(red_p)), gdal.Open(path(nir_p))
    win = [int(v) for v in sys.argv[4:8]] if len(sys.argv) >= 8 else [0, 0, red_ds.RasterXSize, red_ds.RasterYSize]
    ok = True

    warnings, errors, _ = vcog.validate(out_p, full_check=True)
    print(f"[validador COG] errores={errors} avisos={warnings}")
    ok &= not errors

    out = gdal.Open(out_p)
    gt_in = red_ds.GetGeoTransform()
    gt_exp = (gt_in[0] + win[0] * gt_in[1], gt_in[1], 0.0, gt_in[3] + win[1] * gt_in[5], 0.0, gt_in[5])
    gt_out = out.GetGeoTransform()
    same_gt = np.allclose(gt_exp, gt_out, rtol=0, atol=1e-9)
    srs_in, srs_out = osr.SpatialReference(wkt=red_ds.GetProjection()), osr.SpatialReference(wkt=out.GetProjection())
    same_crs = srs_in.GetAuthorityCode(None) == srs_out.GetAuthorityCode(None) and srs_out.GetAuthorityCode(None) is not None
    same_size = (out.RasterXSize, out.RasterYSize) == (win[2], win[3])
    print(f"[georreferencia] geotransform igual={same_gt} {gt_out}; EPSG entrada={srs_in.GetAuthorityCode(None)} salida={srs_out.GetAuthorityCode(None)}; tamaño igual={same_size}")
    print(f"[estructura] {out.GetMetadata('IMAGE_STRUCTURE')} bloque={out.GetRasterBand(1).GetBlockSize()} nodata={out.GetRasterBand(1).GetNoDataValue()}")
    ok &= same_gt and same_crs and same_size

    r, rnd, rs, ro = read(red_ds, win)
    n, nnd, ns, no = read(nir_ds, win)
    valid = np.ones_like(r, dtype=bool)
    if rnd is not None:
        valid &= r != rnd
    if nnd is not None:
        valid &= n != nnd
    rr, nn = r * rs + ro, n * ns + no
    den = nn + rr
    valid &= den != 0
    ref = np.full(r.shape, np.nan, dtype=np.float32)
    ref[valid] = ((nn[valid] - rr[valid]) / den[valid]).astype(np.float32)

    got = out.GetRasterBand(1).ReadAsArray().astype(np.float32)
    mask_equal = np.array_equal(np.isnan(ref), np.isnan(got))
    both = ~np.isnan(ref) & ~np.isnan(got)
    diff = np.abs(ref[both].astype(np.float64) - got[both].astype(np.float64))
    maxdiff = float(diff.max()) if diff.size else 0.0
    exact = int((diff == 0).sum())
    print(f"[NDVI] píxeles={ref.size} válidos={int(both.sum())} nodata={int(np.isnan(ref).sum())} "
          f"máscara idéntica={mask_equal} dif. máx={maxdiff:.3e} idénticos={exact}/{diff.size} (tolerancia {TOL})")
    print(f"[escala] rojo scale={rs} offset={ro}; nir scale={ns} offset={no}")
    ok &= mask_equal and maxdiff <= TOL

    print("RESULTADO:", "PASA" if ok else "FALLA")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
