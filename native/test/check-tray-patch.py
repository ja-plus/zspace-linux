#!/usr/bin/env python3
"""Verify that every Linux tray positioning hook reached the staged bundle."""
import runpy
import sys
from pathlib import Path

patcher = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'patches' / 'patch_app.py'))
required = {
    'tray-linux-doubleclick', 'tray-popup-pos', 'tray-popup-create',
    'tray-popup-bounds', 'tray-popup-initial-show', 'tray-show-position',
    'tray-popup-linux-spa', 'tray-popup-linux-route',
}
source = Path(sys.argv[1]).read_text(encoding='utf-8')
for name, _, replacement in patcher['TRAY_PATCHES']:
    if name in required:
        count = source.count(replacement)
        if count != 1:
            sys.exit(f'{name}: expected exactly one patched hook, found {count}')
        required.remove(name)
if required:
    sys.exit(f'missing patch definitions: {sorted(required)}')
