#!/usr/bin/env python3
"""Regenerate every app icon from the SVG masters in src-tauri/icons.

Masters:
  icon.svg                     full rounded tile (Windows, Linux, web, Android legacy)
  icon-mac.svg                 tile on Apple's icon grid with transparent margin (.icns)
  icon-android-foreground.svg  mark only, inside the adaptive-icon safe zone

Needs Google Chrome or Chromium (to render the SVGs), Pillow, and the
Tauri CLI from node_modules (to build .icns/.ico).
Run from the repository root: python3 scripts/generate-app-icons.py
"""
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parent.parent
ICONS = ROOT / 'src-tauri' / 'icons'
PUBLIC = ROOT / 'public'
ANDROID_RES = ROOT / 'src-tauri' / 'gen' / 'android' / 'app' / 'src' / 'main' / 'res'
ACCENT = (77, 107, 254, 255)  # #4D6BFE, also ic_launcher_background in values/colors.xml
DENSITIES = {'mdpi': 48, 'hdpi': 72, 'xhdpi': 96, 'xxhdpi': 144, 'xxxhdpi': 192}


def chrome() -> str:
    for name in ('google-chrome', 'chromium', 'chromium-browser', 'chrome'):
        path = shutil.which(name)
        if path:
            return path
    mac = '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'
    if os.path.exists(mac):
        return mac
    sys.exit('Chrome or Chromium is required to render the SVG masters.')


def render(svg: Path, out: Path) -> Image.Image:
    subprocess.run([
        chrome(), '--headless=new', '--disable-gpu', '--hide-scrollbars', '--no-sandbox',
        '--default-background-color=00000000', '--window-size=1024,1024',
        f'--screenshot={out}', svg.as_uri(),
    ], check=True, capture_output=True)
    return Image.open(out).convert('RGBA')


def tauri_icon(source: Path, out_dir: Path) -> None:
    npx = 'npx.cmd' if os.name == 'nt' else 'npx'
    subprocess.run([npx, 'tauri', 'icon', str(source), '-o', str(out_dir)], cwd=ROOT, check=True, capture_output=True)


def resized(image: Image.Image, size: int) -> Image.Image:
    return image.resize((size, size), Image.LANCZOS)


def round_icon(foreground: Image.Image) -> Image.Image:
    """Accent disc with the mark enlarged to fill it like the square icon."""
    mark = foreground.resize((1331, 1331), Image.LANCZOS).crop((153, 153, 1177, 1177))
    mask = Image.new('L', (1024, 1024), 0)
    ImageDraw.Draw(mask).ellipse((0, 0, 1023, 1023), fill=255)
    disc = Image.new('RGBA', (1024, 1024), (0, 0, 0, 0))
    disc.paste(Image.new('RGBA', (1024, 1024), ACCENT), (0, 0), mask)
    disc.alpha_composite(mark)
    return disc


def main() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        full = render(ICONS / 'icon.svg', work / 'icon.png')
        render(ICONS / 'icon-mac.svg', work / 'icon-mac.png')
        foreground = render(ICONS / 'icon-android-foreground.svg', work / 'foreground.png')
        tauri_icon(work / 'icon.png', work / 'full')
        tauri_icon(work / 'icon-mac.png', work / 'mac')

        shutil.copy(work / 'full' / 'icon.png', ICONS / 'icon.png')
        shutil.copy(work / 'full' / 'icon.ico', ICONS / 'icon.ico')
        shutil.copy(work / 'mac' / 'icon.icns', ICONS / 'icon.icns')

        resized(full, 192).save(PUBLIC / 'icon-192.png')
        resized(full, 512).save(PUBLIC / 'icon-512.png')
        shutil.copy(work / 'icon-mac.png', PUBLIC / 'icon-mac.png')
        resized(full, 256).save(PUBLIC / 'favicon.png')
        resized(full, 64).save(PUBLIC / 'favicon.ico', sizes=[(16, 16), (32, 32), (48, 48), (64, 64)])

        rounded = round_icon(foreground)
        for density, size in DENSITIES.items():
            folder = ANDROID_RES / f'mipmap-{density}'
            resized(full, size).save(folder / 'ic_launcher.png')
            resized(rounded, size).save(folder / 'ic_launcher_round.png')
            resized(foreground, size * 108 // 48).save(folder / 'ic_launcher_foreground.png')
    print('Icons regenerated.')


if __name__ == '__main__':
    main()
