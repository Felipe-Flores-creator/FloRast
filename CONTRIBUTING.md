# Cómo contribuir a FloRast

**Español** | [English](CONTRIBUTING.en.md)

Gracias por querer mejorar FloRast. Se aceptan propuestas de cambios (*pull requests*) al
repositorio oficial: https://github.com/Felipe-Flores-creator/FloRast

## Antes de empezar: la licencia

FloRast es software libre con licencia MIT ([LICENSE](LICENSE)). Puede hacer un *fork*, cambiarlo y usarlo
como quiera, conservando el aviso de autoría de Felipe Flores Cuadra.

Al enviar una contribución acepta que se publique con la misma licencia MIT y declara que el trabajo es
suyo, o que tiene derecho a aportarlo. El historial del repositorio conserva su autoría.

El complemento de QGIS (carpeta `qgis/`) tiene licencia GPL versión 2 o posterior, y las
contribuciones a esa carpeta se rigen por ella.

## Cómo proponer un cambio

1. Para cambios grandes, abra primero un *issue* y explique la idea. Así se evita trabajo que no se
   pueda aceptar.
2. Haga un *fork*, cree una rama y haga sus cambios.
3. Compruebe que las pruebas pasan:

   ```
   cargo test --workspace
   ```

4. Abra el *pull request* contra la rama `main`, diciendo qué cambia y por qué.

Felipe Flores revisa cada propuesta y decide si se acepta, se pide un cambio o se rechaza.

## Estilo

- Mensajes de commit, comentarios y documentación en español; se acepta inglés si no escribe
  español. La documentación en inglés
  (`README.en.md`, `docs/en/`) se mantiene a la par de la versión en español.
- Si cambia un resultado medido (memoria, tiempo, exactitud), indique cómo lo midió.

## Errores y preguntas

Abra un *issue* en https://github.com/Felipe-Flores-creator/FloRast/issues o escriba a
felipe.ignacio.geo@gmail.com.
