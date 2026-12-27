# Cómo contribuir a FloRast

**Español** | [English](CONTRIBUTING.en.md)

Gracias por querer mejorar FloRast. Se aceptan propuestas de cambios (*pull requests*) al
repositorio oficial: https://github.com/Felipe-Flores-creator/FloRast

## Antes de empezar: la licencia

FloRast es software libre con licencia MIT ([LICENSE](LICENSE)). Puede hacer un *fork*, cambiarlo y usarlo
como quiera, conservando el aviso de autoría de Felipe Flores Cuadra.

Al participar acepta el [código de conducta](CODE_OF_CONDUCT.es.md). Quién decide y cómo llegar a ser
mantenedor está en [GOVERNANCE.es.md](GOVERNANCE.es.md).

Al enviar una contribución acepta que se publique con la misma licencia MIT y declara que el trabajo es
suyo, o que tiene derecho a aportarlo. El historial del repositorio conserva su autoría.

El complemento de QGIS (carpeta `qgis/`) tiene licencia GPL versión 2 o posterior, y las
contribuciones a esa carpeta se rigen por ella.

## Cómo proponer un cambio

1. Para cambios grandes, abra primero un *issue* y explique la idea. Así se evita trabajo que no se
   pueda aceptar.
2. Haga un *fork*, cree una rama y haga sus cambios.
3. Compruebe que las pruebas pasan (la [guía de desarrollo](docs/GUIA_DE_DESARROLLO.md) explica cómo compilar y dónde está
   cada cosa):

   ```
   cargo test --workspace
   ```

4. Abra el *pull request* contra la rama `main`, diciendo qué cambia y por qué.

Un mantenedor revisa cada propuesta y responde en el mismo *pull request*: la acepta, pide un cambio o la rechaza
explicando por qué.

## Aviso de licencia

Cada archivo fuente nuevo empieza con su licencia y el titular de los derechos, que es quien lo escribe:

```
// SPDX-FileCopyrightText: 2026 Su Nombre
// SPDX-License-Identifier: MIT
```

En `qgis/` la licencia es `GPL-2.0-or-later`.

## Pruebas y versiones

- Las pruebas automáticas corren en GitHub Actions (Windows) en cada *pull request* que toque el código: `tests.yml` (motor,
  lectura y escritura, reproyección, STAC, vectores, LiDAR y superresolución) y `geoia.yml` (modelos y Python).
- Una versión sale al subir una etiqueta `vX.Y.Z`: `release.yml` corre todas esas pruebas, construye el paquete de Python en un Windows limpio, lo
  prueba instalado y lo publica en GitHub con las notas de `docs/releases/`. Después un mantenedor lo sube a PyPI.
- Una versión no se publica si falla alguna prueba.

## Estilo

- Mensajes de commit, comentarios y documentación en español; se acepta inglés si no escribe
  español. La documentación en inglés
  (`README.md`, `docs/en/`) se mantiene a la par de la versión en español.
- Si cambia un resultado medido (memoria, tiempo, exactitud), indique cómo lo midió.

## Errores y preguntas

Abra un *issue* en https://github.com/Felipe-Flores-creator/FloRast/issues o escriba a
felipe.ignacio.geo@gmail.com.
