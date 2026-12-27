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
3. Check that the tests pass (the [developer guide](docs/en/DEVELOPER_GUIDE.md) explains how to build and where things
   are):

   ```
   cargo test --workspace
   ```

4. Open the pull request against the `main` branch, saying what changes and why.

A maintainer reviews every proposal and answers in the pull request: it is accepted, changes are requested, or it is
rejected with a reason.

By taking part you accept the [code of conduct](CODE_OF_CONDUCT.md). Who decides, and how to become a maintainer, is in
[GOVERNANCE.md](GOVERNANCE.md).

## License header

Every new source file starts with its license and the copyright holder, which is whoever writes it:

```
// SPDX-FileCopyrightText: 2026 Your Name
// SPDX-License-Identifier: MIT
```

In `qgis/` the license is `GPL-2.0-or-later`.

## Tests and releases

- Automated tests run on GitHub Actions (Windows) on every pull request that touches the code: `tests.yml` (engine, input
  and output, reprojection, STAC, vectors, LiDAR and super-resolution) and `geoia.yml` (models and Python).
- Pushing a `vX.Y.Z` tag makes a release: `release.yml` runs all those tests, builds the Python package on a clean Windows machine, tests it
  once installed and publishes it on GitHub with the notes in `docs/releases/`. A maintainer then uploads it to PyPI.
- A version is not published if any test fails.

## Style

- Commit messages, code comments and documentation are written in Spanish; English is fine if you
  do not write Spanish. The English documentation (`README.md`, `docs/en/`) is kept in step with
  the Spanish version.
- If you change a measured result (memory, time, accuracy), say how you measured it.

## Bugs and questions

Open an issue at https://github.com/Felipe-Flores-creator/FloRast/issues or write to
felipe.ignacio.geo@gmail.com.
