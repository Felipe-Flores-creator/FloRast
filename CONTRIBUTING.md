# Cómo contribuir a FloRast

**Español** | [English](CONTRIBUTING.en.md)

Gracias por querer mejorar FloRast. Se aceptan propuestas de cambios (*pull requests*) al
repositorio oficial: https://github.com/Felipe-Flores-creator/FloRast

## Antes de empezar: lo que dice la licencia

FloRast no es software de código abierto: su licencia ([LICENSE](LICENSE), versión 1.2) prohíbe
modificarlo o distribuir versiones modificadas, **salvo para proponer cambios a este repositorio**
(sección 1 f). En la práctica:

- Puede hacer un *fork* en GitHub y cambiar su copia para preparar un *pull request*.
- Esa copia no se puede usar en producción ni publicar como otro programa o paquete.
- Al enviar una contribución, acepta la sección 10 de la licencia: declara que el trabajo es suyo
  (o que tiene derecho a aportarlo) y le da a Felipe Flores permiso para usarlo, cambiarlo y
  distribuirlo, también bajo licencia comercial. La contribución pasa a ser parte de FloRast.
- Contribuir no da derecho a pago. El historial del repositorio conserva su autoría.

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
