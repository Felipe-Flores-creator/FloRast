# Dependencias parcheadas

## `async-tiff` 0.4.0 (MIT OR Apache-2.0, developmentseed)

Copia de la versión publicada en crates.io con cambios mínimos, aplicada mediante
`[patch.crates-io]` en el `Cargo.toml` del workspace. El diff exacto contra el
original está en `async-tiff.florast.patch`.

| Cambio | Motivo | Cómo se encontró |
|---|---|---|
| Feature `zstd` opcional (activa por defecto) | `zstd` arrastra `zstd-sys` (C); FloRast decodifica ZSTD con `ruzstd` (Rust puro) | Revisión de dependencias (Fase 0) |
| `read_tag_value`: `checked_mul(..).unwrap()` → error, y tope de 256 MiB por valor de etiqueta | Con un conteo corrupto, el `unwrap` hacía panic o `Vec::with_capacity(count)` reservaba ~64 GB y **abortaba el proceso** | Prueba de mutaciones de la Fase 1 (traza con asignador instrumentado) |
| `IfdReader::read`: `HashMap::with_capacity(tag_count)` acotado a 1024 | `tag_count` es un u64 de la cabecera en BigTIFF: mismo riesgo de reserva gigante | Revisión del mismo código |
| `ImageFileDirectory::strips_to_tiles`: las franjas se exponen como teselas del ancho de la imagen | async-tiff solo lee TIFF teselados; muchos ortomosaicos de dron vienen por franjas | Pedido de mosaicos de dron (2026-12-18) |

Defectos conocidos que **no** se parchean aquí y que FloRast mitiga por su cuenta
(`florast-io`):

- Varios `expect` e índices sin verificar (`ifd.rs` 388 y 802, `metadata/reader.rs` 275)
  hacen panic con archivos corruptos. FloRast envuelve cada llamada en
  `catch_unwind` y lo informa como `CorruptFile`.
- El decodificador LZW hace `expect` ante datos corruptos, y los decodificadores no
  limitan el tamaño de salida. FloRast registra sus propios decodificadores acotados.
- Las teselas de borde no se recortan (al contrario de lo que dice un comentario);
  FloRast recorta.
- Peticiones de rango del tamaño que declare la cabecera. FloRast usa un lector
  protegido (`guard.rs`) que las recorta al tamaño del archivo y les pone un tope.

**Pendiente (requiere aprobación del usuario, es una acción pública):** reportar
estos defectos y proponer los parches a <https://github.com/developmentseed/async-tiff>.
Cuando estén publicados upstream, quitar esta copia y el `[patch.crates-io]`.
