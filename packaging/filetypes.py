"""Lists every file type the app reads, for the installers.

    python packaging/filetypes.py OUT.iss      Inno Setup registry lines for "Open with"
    python packaging/filetypes.py              just the extensions, space separated
"""
import os
import sys

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
import formats

EXTS = sorted(set(formats.READ_EXTS))

if len(sys.argv) < 2:
    print(" ".join(EXTS))
else:
    lines = []
    for ext in EXTS:
        lines.append(r'Root: HKA; Subkey: "{#AppKey}\SupportedTypes"; ValueType: string; '
                     + f'ValueName: "{ext}"; ValueData: ""; Tasks: openwith')
        lines.append(r'Root: HKA; Subkey: "Software\Classes' + f"\\{ext}"
                     + r'\OpenWithList\{#AppExe}"; Flags: uninsdeletekey; Tasks: openwith')
    with open(sys.argv[1], "w", encoding="utf-8") as fh:
        fh.write("\n".join(lines) + "\n")
