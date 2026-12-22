"""Rebuilds the fonts in this folder. Needs curl and `pip install fonttools`.
Licences: OFL.txt and MIT.txt next to this file.

Every font here is cut down to what image.rs uses: outlines and widths, no
hinting or ligatures. Box drawing, blocks, braille and powerline shapes are left
out because image.rs draws those itself.
"""
import subprocess, tempfile, zipfile
from pathlib import Path
from fontTools import subset
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.recordingPen import DecomposingRecordingPen
from fontTools.pens.transformPen import TransformPen
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import TTFont
from fontTools.varLib.instancer import instantiateVariableFont

OUT = Path(__file__).parent
TMP = Path(tempfile.mkdtemp())
NOTO = "https://raw.githubusercontent.com/google/fonts/main/ofl"
JETBRAINS = "https://raw.githubusercontent.com/JetBrains/JetBrainsMono/19371302b95d218af43299bce79ddbddd0bc364d/fonts/ttf"
AWESOME = "https://raw.githubusercontent.com/FortAwesome/Font-Awesome/v4.7.0/fonts/fontawesome-webfont.ttf"
NERD = "https://github.com/ryanoasis/nerd-fonts/releases/download/v3.4.0/NerdFontsSymbolsOnly.zip"


def get(url):
    path = TMP / url.split("/")[-1]
    subprocess.run(["curl", "-sSfL", "-o", path, url], check=True)
    return path


def chars(*ranges):
    return {c for first, last in ranges for c in range(first, last + 1)}


def cut(font, wanted, out):
    options = subset.Options(hinting=False, layout_features=[], notdef_outline=True)
    options.drop_tables += ["GSUB", "GPOS", "GDEF", "STAT", "gasp"]
    subsetter = subset.Subsetter(options)
    subsetter.populate(unicodes=wanted)
    subsetter.subset(font)
    font.save(OUT / out)


def join(name, copyright, sources, out):
    """One font from several; the first source that has a character wins."""
    glyphs, widths, cmap = {".notdef": TTGlyphPen(None).glyph()}, {".notdef": (500, 0)}, {}
    for font, wanted in sources:
        scale, drawn, advance = 1000 / font["head"].unitsPerEm, font.getGlyphSet(), font["hmtx"]
        for char, source in font.getBestCmap().items():
            if char not in wanted or char in cmap:
                continue
            shape, pen = DecomposingRecordingPen(drawn), TTGlyphPen(None)
            drawn[source].draw(shape)
            shape.replay(TransformPen(pen, (scale, 0, 0, scale, 0, 0)))
            cmap[char] = f"u{char:X}"
            glyphs[cmap[char]] = pen.glyph()
            widths[cmap[char]] = (round(advance[source][0] * scale), 0)
    font = FontBuilder(1000)
    font.setupGlyphOrder(list(glyphs))
    font.setupCharacterMap(cmap)
    font.setupGlyf(glyphs)
    font.setupHorizontalMetrics({g: (w, glyphs[g].xMin if glyphs[g].numberOfContours else 0) for g, (w, _) in widths.items()})
    font.setupHorizontalHeader(ascent=800, descent=-200)
    font.setupNameTable({"familyName": name, "styleName": "Regular", "copyright": copyright, "licenseDescription": "SIL Open Font License 1.1"})
    font.setupOS2()
    font.setupPost(keepGlyphNames=False)
    font.save(OUT / out)


text = chars((0x20, 0x24FF), (0x25A0, 0x27FF), (0x2900, 0xDFFF), (0xE0A0, 0xE0A2), (0xF900, 0xFFFF))
regular = set(TTFont(get(f"{JETBRAINS}/JetBrainsMono-Regular.ttf")).getBestCmap())
for style in ("Regular", "Bold", "Italic", "BoldItalic"):
    cut(TTFont(get(f"{JETBRAINS}/JetBrainsMono-{style}.ttf")), text, f"JetBrainsMono-{style}.ttf")

emoji = instantiateVariableFont(TTFont(get(f"{NOTO}/notoemoji/NotoEmoji%5Bwght%5D.ttf")), {"wght": 500})
cut(emoji, chars((0x2000, 0x32FF), (0x1F000, 0x1FBFF)), "NotoEmoji.ttf")

symbols = chars(
    (0x2000, 0x24FF), (0x25A0, 0x27FF), (0x2900, 0x2BFF),
    (0x1F0A0, 0x1F1FF), (0x1F780, 0x1F8FF), (0x1FB3C, 0x1FBFF),  # cards, shapes, arrows, mosaics
) - regular
noto_symbols = instantiateVariableFont(TTFont(get(f"{NOTO}/notosanssymbols/NotoSansSymbols%5Bwght%5D.ttf")), {"wght": 400})
join("Symbols", "Copyright 2022 The Noto Project Authors", [
    (TTFont(get(f"{NOTO}/notosanssymbols2/NotoSansSymbols2-Regular.ttf")), symbols),
    (noto_symbols, symbols),
    (TTFont(get(f"{NOTO}/notosansmath/NotoSansMath-Regular.ttf")), symbols),
], "Symbols.ttf")

# Nerd Font icons, only the sets under MIT or OFL: Font Awesome 4.7 from its own
# OFL font, then Weather Icons, Seti, Devicons, Octicons and IEC power symbols.
with zipfile.ZipFile(get(NERD)) as archive:
    archive.extract("SymbolsNerdFontMono-Regular.ttf", TMP)
join("Icons", "Dave Gandy, Erik Flowers and others, see OFL.txt and MIT.txt", [
    (TTFont(get(AWESOME)), chars((0xF000, 0xF2E0))),
    (TTFont(TMP / "SymbolsNerdFontMono-Regular.ttf"), chars(
        (0x23FB, 0x23FE), (0xE300, 0xE3E3), (0xE5FA, 0xE6B7), (0xE700, 0xE8EF), (0xF400, 0xF533))),
], "Icons.ttf")

for path in sorted(OUT.glob("*.ttf")):
    print(path.stat().st_size, path.name)
