// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

// Prueba desechable de Fase 0: proj-core 0.13.1 y proj4rs 0.3.1 frente a PROJ (pyproj).
// Escribe CSV: lon,lat y, para cada librería, WGS84→32719, WGS84→32718,
// 32718→32719 (desde sus propias coordenadas 32718) y 32719→WGS84 (ida y vuelta).
use proj_core::Transform;
use proj4rs::proj::Proj;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let pc_19 = Transform::new("EPSG:4326", "EPSG:32719")?;
    let pc_18 = Transform::new("EPSG:4326", "EPSG:32718")?;
    let pc_1819 = Transform::new("EPSG:32718", "EPSG:32719")?;
    let pc_19inv = Transform::new("EPSG:32719", "EPSG:4326")?;

    let ll = Proj::from_proj_string("+proj=longlat +datum=WGS84 +no_defs")?;
    let u19 = Proj::from_proj_string("+proj=utm +zone=19 +south +datum=WGS84 +units=m +no_defs")?;
    let u18 = Proj::from_proj_string("+proj=utm +zone=18 +south +datum=WGS84 +units=m +no_defs")?;
    let p4 = |src: &Proj, dst: &Proj, x: f64, y: f64| -> Result<(f64, f64), Box<dyn std::error::Error>> {
        let mut p = (x, y, 0.0);
        proj4rs::transform::transform(src, dst, &mut p)?;
        Ok((p.0, p.1))
    };

    println!("lon,lat,pc19x,pc19y,pc18x,pc18y,pc1819x,pc1819y,pcrtlon,pcrtlat,p419x,p419y,p418x,p418y,p41819x,p41819y,p4rtlon,p4rtlat");
    let n = 60;
    for i in 0..n {
        for j in 0..n {
            let lon = -73.5 + 4.0 * f64::from(i) / f64::from(n - 1);
            let lat = -35.8 + 2.6 * f64::from(j) / f64::from(n - 1);
            let (a, b) = pc_19.convert((lon, lat))?;
            let (c, d) = pc_18.convert((lon, lat))?;
            let (e, f) = pc_1819.convert((c, d))?;
            let (g, h) = pc_19inv.convert((a, b))?;
            let (q19x, q19y) = p4(&ll, &u19, lon.to_radians(), lat.to_radians())?;
            let (q18x, q18y) = p4(&ll, &u18, lon.to_radians(), lat.to_radians())?;
            let (qcx, qcy) = p4(&u18, &u19, q18x, q18y)?;
            let (rl, rb) = p4(&u19, &ll, q19x, q19y)?;
            println!(
                "{lon:.10},{lat:.10},{a:.6},{b:.6},{c:.6},{d:.6},{e:.6},{f:.6},{g:.12},{h:.12},{q19x:.6},{q19y:.6},{q18x:.6},{q18y:.6},{qcx:.6},{qcy:.6},{:.12},{:.12}",
                rl.to_degrees(),
                rb.to_degrees()
            );
        }
    }
    Ok(())
}
