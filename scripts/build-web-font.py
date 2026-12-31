#!/usr/bin/env python3
"""Builds the Japanese font the browser build downloads (web/pkg/japanese.ttf).

A browser build of Slint only has a Latin font and cannot use the ones of the
device. This cuts Noto Sans JP down to the characters of JIS X 0208 (kana and
the level 1 and 2 kanji) and of Windows' extension of it (circled numbers, more
kanji of names), and adds the symbols the UI uses.

Needs npm to fetch the fonts (SIL Open Font License) and `pip install fonttools`.
"""

import io
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

from fontTools import merge, subset
from fontTools.ttLib import TTFont

ROOT = Path(__file__).resolve().parent.parent
OUTPUT = ROOT / "web/pkg/japanese.ttf"
TEXT = ("@expo-google-fonts/noto-sans-jp@0.4.4", "400Regular/NotoSansJP_400Regular.ttf")
SYMBOLS = (
    "@expo-google-fonts/noto-sans-symbols-2@0.4.1",
    "400Regular/NotoSansSymbols2_400Regular.ttf",
)


def japanese():
    # Both, as they map a few symbols to different characters.
    for encoding in ("euc_jp", "cp932"):
        for lead in range(0x81, 0xFD):
            for trail in range(0x40, 0xFF):
                try:
                    decoded = bytes([lead, trail]).decode(encoding)
                except UnicodeDecodeError:
                    continue
                if len(decoded) == 1 and not 0xE000 <= ord(decoded) < 0xF900:
                    yield decoded


def characters_of_the_ui():
    files = [*ROOT.glob("crates/client/flequit-ui/ui/**/*.slint"), *ROOT.glob("i18n/*/LC_MESSAGES/*.po")]
    return {char for file in files for char in file.read_text("utf-8") if char.isprintable()}


def fetch(package, member, directory):
    name = subprocess.run(
        ["npm", "pack", "--silent", package],
        cwd=directory, check=True, capture_output=True, text=True,
    ).stdout.split()[-1]
    with tarfile.open(Path(directory) / name) as archive:
        return TTFont(io.BytesIO(archive.extractfile(f"package/{member}").read()))


def cut(font, characters):
    options = subset.Options(layout_features=["ccmp", "locl", "mark", "mkmk", "kern"])
    options.hinting = False
    subsetter = subset.Subsetter(options)
    subsetter.populate(unicodes=[ord(char) for char in characters])
    subsetter.subset(font)
    return font


def main():
    half_width = {chr(code) for code in (*range(0x20, 0x7F), *range(0xFF61, 0xFFA0))}
    ui = characters_of_the_ui()
    wanted = set(japanese()) | half_width | set("–—•…") | ui

    with tempfile.TemporaryDirectory() as directory:
        text = fetch(*TEXT, directory)
        symbols = fetch(*SYMBOLS, directory)
        lacking = {char for char in ui if ord(char) not in text.getBestCmap()}
        missing = {char for char in lacking if ord(char) not in symbols.getBestCmap()}
        if missing:
            print(f"no font has: {' '.join(sorted(missing))}", file=sys.stderr)

        parts = []
        for name, font, characters in (("text", text, wanted), ("symbols", symbols, lacking)):
            path = Path(directory) / f"{name}.ttf"
            cut(font, characters).save(path)
            parts.append(str(path))
        OUTPUT.parent.mkdir(parents=True, exist_ok=True)
        merge.Merger().merge(parts).save(OUTPUT)
    print(f"{OUTPUT.relative_to(ROOT)}: {OUTPUT.stat().st_size} bytes")


if __name__ == "__main__":
    main()
