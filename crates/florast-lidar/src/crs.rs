// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Código EPSG horizontal de un archivo LAS.

use las::Header;

/// Código EPSG del CRS horizontal declarado (claves GeoTIFF o WKT), si lo hay.
pub fn epsg_of(h: &Header) -> Option<u32> {
    let wkt = || {
        let b = h.get_wkt_crs_bytes()?;
        epsg_from_wkt(&String::from_utf8_lossy(b))
    };
    let keys = || {
        let k = h.get_geotiff_crs().ok().flatten()?;
        let valid = |c: &u16| (1024..32767).contains(c);
        k.get_projected_crs_geo_key_value()
            .filter(valid)
            .or_else(|| {
                // Con modelo proyectado, la clave geográfica es solo la base:
                // usarla daría un CRS equivocado.
                (k.get_gt_model_type_geo_key_value() != Some(1))
                    .then(|| k.get_geodetic_crs_geo_key_value().filter(valid))
                    .flatten()
            })
            .map(u32::from)
    };
    if h.has_wkt_crs() {
        wkt().or_else(keys)
    } else {
        keys().or_else(wkt)
    }
}

/// Código EPSG del CRS horizontal de un WKT 1 o 2. Con un CRS compuesto toma
/// la parte horizontal. Solo mira la autoridad del propio CRS, no la de su
/// datum, elipsoide o unidades.
pub fn epsg_from_wkt(wkt: &str) -> Option<u32> {
    let up = wkt.to_ascii_uppercase();
    let node = [
        "PROJCS[",
        "PROJCRS[",
        "PROJECTEDCRS[",
        "GEOGCS[",
        "GEOGCRS[",
        "GEOGRAPHICCRS[",
        "GEODCRS[",
    ]
    .iter()
    .find_map(|k| up.find(k).map(|i| i + k.len()))?;
    let body = up.get(node..)?;
    let (mut depth, mut quoted) = (0i32, false);
    for (i, c) in body.char_indices() {
        match c {
            '"' => quoted = !quoted,
            _ if quoted => {}
            '[' => {
                if depth == 0 {
                    let head = body.get(..i)?;
                    let word = head.rsplit([',', ' ', '\n', '\r', '\t']).next()?;
                    if word == "AUTHORITY" || word == "ID" {
                        let mut f = body
                            .get(i + 1..)?
                            .split([',', ']'])
                            .map(|s| s.trim().trim_matches('"'));
                        if f.next() == Some("EPSG") {
                            return f.next()?.parse().ok();
                        }
                    }
                }
                depth += 1;
            }
            ']' => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wkt_horizontal_code() {
        let utm = r#"PROJCS["WGS 84 / UTM zone 19S",GEOGCS["WGS 84",DATUM["WGS_1984",SPHEROID["WGS 84",6378137,298.257223563,AUTHORITY["EPSG","7030"]],AUTHORITY["EPSG","6326"]],AUTHORITY["EPSG","4326"]],UNIT["metre",1,AUTHORITY["EPSG","9001"]],AUTHORITY["EPSG","32719"]]"#;
        assert_eq!(epsg_from_wkt(utm), Some(32719));
        let compound = format!(
            r#"COMPD_CS["x",{utm},VERT_CS["EGM96",VERT_DATUM["E",2005,AUTHORITY["EPSG","5171"]],AUTHORITY["EPSG","5773"]]]"#
        );
        assert_eq!(epsg_from_wkt(&compound), Some(32719));
        // Sin código propio no se toma el de la base geográfica.
        let own = r#"PROJCS["local",GEOGCS["WGS 84",AUTHORITY["EPSG","4326"]],UNIT["m",1]]"#;
        assert_eq!(epsg_from_wkt(own), None);
        let v2 = r#"PROJCRS["a [b], c",BASEGEOGCRS["WGS 84",ID["EPSG",4326]],ID["EPSG",32718]]"#;
        assert_eq!(epsg_from_wkt(v2), Some(32718));
        assert_eq!(
            epsg_from_wkt(r#"GEOGCS["WGS 84",AUTHORITY["EPSG","4326"]]"#),
            Some(4326)
        );
        assert_eq!(epsg_from_wkt("basura"), None);
        assert_eq!(epsg_from_wkt("PROJCS["), None);
    }
}
