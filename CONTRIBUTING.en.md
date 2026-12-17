# Contributing to FloRast

[Español](CONTRIBUTING.md) | **English**

Thank you for wanting to improve FloRast. Pull requests to the official repository are welcome:
https://github.com/Felipe-Flores-creator/FloRast

## Before you start: what the license says

FloRast is not open-source software: its license ([LICENSE](LICENSE), version 1.2, in Spanish;
[English translation for reference](LICENSE.en.md)) forbids modifying it or distributing modified
versions, **except to propose changes to this repository** (section 1 f). In practice:

- You may fork it on GitHub and change your copy to prepare a pull request.
- That copy may not be used in production or published as another program or package.
- By submitting a contribution you accept section 10 of the license: you declare the work is yours
  (or that you have the right to contribute it) and you give Felipe Flores permission to use,
  change and distribute it, including under a commercial license. The contribution becomes part of
  FloRast.
- Contributing does not give any right to payment. The repository history keeps your authorship.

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
