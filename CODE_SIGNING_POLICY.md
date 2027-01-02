# Code signing policy

**Version 2.0.0 is not signed yet.** This page says how later versions will be signed, if SignPath Foundation accepts the project.

Free code signing provided by [SignPath.io](https://about.signpath.io), certificate by [SignPath Foundation](https://signpath.org)

## What is signed

Release downloads on the [Releases page](https://github.com/Lilmill2000/deep-field-viewer/releases): `Deep Field Viewer.exe` (the app) and `Deep Field Viewer.com` (its helper for the command line), each built for x86-64 and for Arm, both in the installer and in the portable zips; `dfv_thumbs-<version>.dll` (the thumbnails for the Windows Explorer, for both kinds of PC, in the installer only); and `DeepFieldViewer-<version>-Setup.exe` (the installer). The download holds no other programs or libraries: the open-source libraries they use are compiled from source and linked into the app and the DLL, and their licences are in `licences.txt` beside it ([the same text here](native/third_party/notices/windows.txt), [for Arm here](native/third_party/notices/windows-arm64.txt)).

Every signed file is built from this repository's source code by the [GitHub Actions workflow](.github/workflows/package-windows.yml) on GitHub-hosted runners, and every release is approved by hand before it is signed.

## Team roles

- Committers and reviewers: [Lilmill2000](https://github.com/Lilmill2000)
- Approvers: [Lilmill2000](https://github.com/Lilmill2000) (repository owner)

Changes from anyone else arrive as pull requests and are reviewed by a committer before they are merged.

## Privacy policy

This program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it.

Deep Field Viewer only reads the images you open and writes the files you export. It keeps a small preview cache in `%LOCALAPPDATA%\DeepFieldViewer`, and remembers its window position and last choices in `window.ini` in the same folder. (Version 1.1.0 and earlier kept an error log there, and the window position in the registry.) All of these stay on your PC, and the uninstaller removes them.
