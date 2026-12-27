# FloRast — Incubation checklist

Self-assessment against the
[OSGeo Project Graduation Checklist](https://github.com/OSGeo/osgeo/blob/master/incubation/documents/graduation_checklist.md),
last updated on 2026-12-27. FloRast is **not** in incubation and is not an OSGeo project: this list shows what is ready and
what is missing. A checked box means that the point is met today.

## Open

- [x] **Open source license:** [MIT](../../LICENSE); the QGIS plugin is [GPL-2.0-or-later](../../qgis/LICENSE).
- [x] **Open communication channel:** [GitHub issues](https://github.com/Felipe-Flores-creator/FloRast/issues). There is no
  mailing list or forum yet.
- [x] **Open decision making process:** [GOVERNANCE.md](../../GOVERNANCE.md).
- [ ] **Active and healthy community:** not yet. There are no outside contributions so far.
- [ ] **Long term viability, with developers from several organisations:** not yet. There is one maintainer.
  [GOVERNANCE.md](../../GOVERNANCE.md) explains how to become one, and forms a steering committee when there are three.

## Copyright and license

- [x] **Source code under an open source license:** [LICENSE](../../LICENSE), with an SPDX header in each source file.
- [x] **Documentation under an open license:** the [user guide](../en/USER_GUIDE.md) is MIT, like the code.
- [x] **Provenance review:** [PROVENANCE_REVIEW.md](PROVENANCE_REVIEW.md).
- [x] **List of copyright holders:** in the summary of the provenance review.
- [x] **Contributors agree to the license policy:** [CONTRIBUTING.en.md](../../CONTRIBUTING.en.md) states the terms, and each
  pull request confirms them in its template, which stays archived with it.

## Process

- [x] **Code under configuration management:** [Git, on GitHub](https://github.com/Felipe-Flores-creator/FloRast).
- [ ] **Issue tracker in use and up to date:** GitHub issues are open, with templates, but have not been used yet.
- [x] **Documented management processes:** [GOVERNANCE.md](../../GOVERNANCE.md),
  [CONTRIBUTING.en.md](../../CONTRIBUTING.en.md), [CODE_OF_CONDUCT.md](../../CODE_OF_CONDUCT.md) and
  [SECURITY.md](../../SECURITY.md).

## Documentation

- [x] **User documentation:** [English](../en/USER_GUIDE.md) and [Spanish](../GUIA_DE_USO.md).
- [x] **Developer documentation, with checkout and build instructions:** [developer guide](../en/DEVELOPER_GUIDE.md).
- [x] **Commented code:** in Spanish; `cargo doc` builds it. It is not published on a website.
- [x] **Enough detail to contribute:** the developer guide has the code map, the rules and an example. The
  [design document](../DESIGN.md) is only in Spanish.

## Releases and tests

- [x] **Defined release process:** in [CONTRIBUTING.en.md](../../CONTRIBUTING.en.md#tests-and-releases), run by
  [`release.yml`](../../.github/workflows/release.yml).
- [x] **Tests run before each release:** required by `release.yml` starting with the version after 0.0.6. Version 0.0.6
  only ran the Python tests in that step.
- [x] **Documented testing process:** [developer guide, section 3](../en/DEVELOPER_GUIDE.md#3-run-the-tests).
- [ ] **Stable release:** the latest version is 0.0.6. The Python API can still change.

## OSGeo committees and community

- [ ] **Project officer:** proposed, Felipe Flores Cuadra.
- [ ] **Logo:** [proposal](florast_logo_740x412.png), not yet reviewed by OSGeo.
- [ ] **OSGeoLive:** not possible today. OSGeoLive is based on Linux and FloRast only supports Windows.
- [x] **Packaged version:** [PyPI](https://pypi.org/project/florast/), for 64-bit Windows.
- [ ] **Project page on osgeo.org:** not requested yet.

**Work with other projects.** There is a QGIS plugin in this repository. FloRast reads and writes formats that GDAL and QGIS
open, and its results are compared with GDAL, PDAL and other tools in [STABILITY.md](../STABILITY.md) (Spanish).
