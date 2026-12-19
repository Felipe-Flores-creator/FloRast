# Contributing to FloRast

[Español](CONTRIBUTING.md) | **English**

Thank you for wanting to improve FloRast. Pull requests to the official repository are welcome:
https://github.com/Felipe-Flores-creator/FloRast

## Before you start: the license

FloRast is open-source software under the MIT license ([LICENSE](LICENSE)). You may fork it, change it and
use it as you like, keeping the copyright notice of Felipe Flores Cuadra.

By submitting a contribution you agree to publish it under the same MIT license and declare that the
work is yours, or that you have the right to contribute it. The repository history keeps your authorship.

The QGIS plugin (`qgis/` folder) is licensed under the GPL version 2 or later, and contributions
to that folder are governed by it.

## How to propose a change

1. For large changes, open an issue first and explain the idea. This avoids work that cannot be
   accepted.
2. Fork the repository, create a branch and make your changes.
3. Check that the tests pass:

   ```
   cargo test --workspace
   ```

4. Open the pull request against the `main` branch, saying what changes and why.

Felipe Flores reviews every proposal and decides whether to accept it, ask for changes or reject
it.

## Style

- Commit messages, code comments and documentation are written in Spanish; English is fine if you
  do not write Spanish. The English documentation (`README.en.md`, `docs/en/`) is kept in step with
  the Spanish version.
- If you change a measured result (memory, time, accuracy), say how you measured it.

## Bugs and questions

Open an issue at https://github.com/Felipe-Flores-creator/FloRast/issues or write to
felipe.ignacio.geo@gmail.com.
