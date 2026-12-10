# Code signing policy

Free code signing provided by [SignPath.io](https://about.signpath.io), certificate by [SignPath Foundation](https://signpath.org)

## What is signed

Release downloads on the [Releases page](https://github.com/Lilmill2000/deep-field-viewer/releases): `Deep Field Viewer.exe` (the app, also inside the portable zip) and `DeepFieldViewer-<version>-Setup.exe` (the installer). Third-party libraries bundled with the app (Qt, libvips, NumPy, OpenCV and the others listed in [requirements.txt](requirements.txt)) are included as their authors publish them and are not re-signed.

Every signed file is built from this repository's source code by the [GitHub Actions workflow](.github/workflows/build.yml) on GitHub-hosted runners, and every release is approved by hand before it is signed.

## Team roles

- Committers and reviewers: [Lilmill2000](https://github.com/Lilmill2000)
- Approvers: [Lilmill2000](https://github.com/Lilmill2000) (repository owner)

Changes from anyone else arrive as pull requests and are reviewed by a committer before they are merged.

## Privacy policy

This program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it.

Deep Field Viewer only reads the images you open and writes the files you export. It keeps a small preview cache and an error log in `%LOCALAPPDATA%\DeepFieldViewer`, and remembers its window position in the registry. All of these stay on your PC, and the uninstaller removes them.
