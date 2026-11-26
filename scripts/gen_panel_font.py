#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""生成面板内嵌字体子集：crates/lrc-panel-linux/assets/panel-font.ttf。

改完 crates/lrc-panel-linux/src/ 下面板文案（任何 .rs 里出现的中文/符号都会算进来）
后重新跑一次：

    python3 scripts/gen_panel_font.py

做三件事：
1. 扫描 crates/lrc-panel-linux/src/ 下所有 .rs 的非 ASCII 字符（注释也算，宁可多带
   不可漏字），并 union ASCII 0x20..0x7e、常用中文标点；
2. 从系统 Droid Sans Fallback（CJK，Apache-2.0，TrueType 轮廓，fontdue 能解析）
   和 DejaVu Sans（拉丁字母/西文符号）分别 subset，把 unitsPerEm 统一成 2048 后
   合并成一个 TTF —— Droid Sans Fallback 本身没有 ASCII 字形，必须借一套拉丁字体；
3. 重新打开产物自检：每个需要的字符在 cmap 里都要有字形，缺一个就打印缺失并退出 1。

脚本是幂等的：源字体不变时，连续两次生成的 panel-font.ttf 字节一致（固定了 name
表和 head.modified，避免时间戳导致差异）。依赖：python3-fonttools（>=4.29）。
"""

import hashlib
import sys
import tempfile
from datetime import datetime, timezone
from pathlib import Path

from fontTools import subset
from fontTools.merge import Merger
from fontTools.ttLib import TTFont
from fontTools.ttLib.scaleUpem import scale_upem

# 仓库根目录（本脚本在 scripts/ 下）。
ROOT = Path(__file__).resolve().parents[1]
SRC_DIR = ROOT / "crates" / "lrc-panel-linux" / "src"
ASSET_DIR = ROOT / "crates" / "lrc-panel-linux" / "assets"
OUT_PATH = ASSET_DIR / "panel-font.ttf"

# 最终字体的 unitsPerEm（Droid 源是 256，×8 放大正好无损；DejaVu 源就是 2048）。
TARGET_UPM = 2048

# CJK 源字体（TrueType 轮廓，Apache-2.0）。环境变量可覆盖。
CJK_FONT_CANDIDATES = [
    "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
]

# 拉丁/西文符号源字体（必须是 TrueType 轮廓；fontdue 不支持 CFF）。
LATIN_FONT_CANDIDATES = [
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
    "/usr/share/fonts/truetype/open-sans/OpenSans-Regular.ttf",
    "/usr/share/fonts/truetype/ubuntu/Ubuntu-R.ttf",
]

# 面板里可能出现的常用中文/排版标点，不论当前源码是否用到都带上。
PANEL_PUNCTUATION = "…—·“”‘’：，。（）、！？；《》"

# 这几次 subset 时丢弃的、fontdue 用不到的表（也是 fontTools merge 的坑）。
DROP_TABLES = [
    "GSUB", "GPOS", "GDEF", "MATH", "FFTM", "DSIG",
    "vhea", "vmtx", "cvt ", "fpgm", "prep", "gasp",
    "hdmx", "LTSH", "VDMX",
]

# fontTools 的 Merger 会把 head.created / head.modified 写成当前时间，这里统一写死成
# 2024-01-01 UTC，保证同一份源码重复执行输出字节一致（幂等）。
FIXED_TIMESTAMP = int(datetime(2024, 1, 1, tzinfo=timezone.utc).timestamp()) + 2082844800


def find_font(candidates, what):
    for cand in candidates:
        path = Path(cand)
        if path.is_file():
            return path
    sys.exit("找不到%s字体，尝试过：\n  %s" % (what, "\n  ".join(candidates)))


def collect_source_chars():
    """扫描面板源码用到的字符：全部非 ASCII + ASCII 可见字符 + 常用标点。"""
    rs_files = sorted(SRC_DIR.rglob("*.rs"))
    if not rs_files:
        sys.exit("没有找到源码：%s" % SRC_DIR)
    chars = set()
    for path in rs_files:
        text = path.read_text(encoding="utf-8")
        chars.update(ch for ch in text if ord(ch) > 0x7E)
    chars.update(chr(cp) for cp in range(0x20, 0x7F))
    chars.update(PANEL_PUNCTUATION)
    return chars, rs_files


def subset_font(font_path, chars, out_path):
    """按字符集 subset，丢掉布局/微调等 fontdue 不需要的表。"""
    font = TTFont(str(font_path))
    options = subset.Options()
    options.drop_tables += DROP_TABLES
    options.layout_features = []
    options.name_IDs = ["*"]
    options.name_legacy = True
    options.name_languages = ["*"]
    options.notdef_outline = True
    options.notdef_glyph = True
    options.recalc_bounds = True
    options.recalc_timestamp = False
    options.hinting = False
    subsetter = subset.Subsetter(options=options)
    # 注意用 sorted：set 的迭代顺序受 PYTHONHASHSEED 影响，不排序会导致同一输入
    # 生成出字节不同的字体（subset 出来的 glyph 顺序会变）。
    subsetter.populate(unicodes=sorted(ord(ch) for ch in chars))
    subsetter.subset(font)
    font.recalcTimestamp = False
    font.save(str(out_path))
    return font


def fix_metrics(merged, latin_hhea, cjk_hhea):
    """合并后统一垂直度量，保证 CJK 与拉丁字形都落在行框内。"""
    hhea = merged["hhea"]
    os2 = merged["OS/2"]
    ascent = max(latin_hhea.ascent, cjk_hhea.ascent)
    descent = min(latin_hhea.descent, cjk_hhea.descent)
    glyf = merged["glyf"]
    for name in merged.getGlyphOrder():
        glyph = glyf[name]
        if hasattr(glyph, "yMax"):
            ascent = max(ascent, glyph.yMax)
        if hasattr(glyph, "yMin"):
            descent = min(descent, glyph.yMin)
    hhea.ascent = ascent
    hhea.descent = descent
    hhea.lineGap = 0
    hmtx = merged["hmtx"]
    pairs = list(hmtx.metrics.items())
    hhea.advanceWidthMax = max(adv for _name, (adv, _lsb) in pairs)
    hhea.minLeftSideBearing = min(lsb for _name, (_adv, lsb) in pairs)
    hhea.minRightSideBearing = min(
        adv - lsb - _glyph_x_max(merged, name) for name, (adv, lsb) in pairs
    )
    hhea.xMaxExtent = max(
        lsb + _glyph_x_max(merged, name) for name, (_adv, lsb) in pairs
    )
    hhea.numberOfHMetrics = len(merged.getGlyphOrder())
    os2.sTypoAscender = ascent
    os2.sTypoDescender = descent
    os2.sTypoLineGap = 0
    os2.usWinAscent = ascent
    os2.usWinDescent = -descent
    cmap = merged.getBestCmap()
    os2.usFirstCharIndex = min(min(cmap), 0x20)
    os2.usLastCharIndex = max(cmap)
    return hhea, os2


def _glyph_x_max(font, name):
    glyph = font["glyf"][name]
    return getattr(glyph, "xMax", 0)


def fix_name_table(merged):
    """写清楚这是子集字体，同时保留版权归属（见 assets/LICENSE-DroidSansFallback.txt）。"""
    copyright_text = (
        "panel-font.ttf is a subset of Droid Sans Fallback "
        "(Copyright 2006-2010 Google Corp., Apache-2.0) and DejaVu Sans "
        "(Bitstream Vera Fonts Copyright / Arev Fonts Copyright). "
        "Generated by scripts/gen_panel_font.py; do not edit by hand."
    )
    updates = {
        0: copyright_text,
        1: "Droid Sans Fallback Panel",
        2: "Regular",
        3: "0.1.0;subset",
        4: "Droid Sans Fallback Panel Regular",
        6: "DroidSansFallbackPanel-Regular",
    }
    for record in merged["name"].names:
        text = updates.get(record.nameID)
        if text is None:
            continue
        try:
            record.string = text.encode(record.getEncoding())
        except (UnicodeEncodeError, LookupError):
            record.string = text.encode("utf-16-be")
            record.platformID = 3
            record.platEncID = 1
            record.langID = 0x409


def strip_glyph_names(merged):
    """post 表降成 3.0（不含字形名）：字形名对渲染无用，能省十几 KB。"""
    post = merged["post"]
    post.formatType = 3.0
    post.glyphOrder = None


def build(cjk_path, latin_path, chars, out_path):
    cjk_font = TTFont(str(cjk_path))
    latin_font = TTFont(str(latin_path))
    cjk_cmap = cjk_font.getBestCmap()
    latin_cmap = latin_font.getBestCmap()

    # ASCII 统一走拉丁字体（Droid 的 space 只有 1/8 em，太窄）；其余字符谁有字形用谁。
    latin_chars = {ch for ch in chars if ord(ch) <= 0x7E}
    remaining = chars - latin_chars
    cjk_chars = {ch for ch in remaining if ord(ch) in cjk_cmap}
    latin_extra = {ch for ch in remaining if ch not in cjk_chars and ord(ch) in latin_cmap}
    latin_chars |= latin_extra
    missing = remaining - cjk_chars - latin_extra
    if missing:
        show = "".join(sorted(missing))
        codes = " ".join("U+%04X" % ord(ch) for ch in sorted(missing))
        sys.exit("字体缺字形（Droid Sans Fallback 和 DejaVu Sans 都没有）：%s [%s]" % (show, codes))

    with tempfile.TemporaryDirectory(prefix="lrc-panel-font-") as tmp:
        tmp_path = Path(tmp)
        cjk_subset = tmp_path / "droid-subset.ttf"
        latin_subset = tmp_path / "latin-subset.ttf"
        subset_font(cjk_path, cjk_chars, cjk_subset)
        subset_font(latin_path, latin_chars, latin_subset)

        # 统一 unitsPerEm：Droid 256 -> 2048 正好是整数倍，轮廓无损。
        cjk = TTFont(str(cjk_subset))
        latin = TTFont(str(latin_subset))
        if latin["head"].unitsPerEm != TARGET_UPM:
            scale_upem(latin, TARGET_UPM)
            latin.save(str(latin_subset))
        if cjk["head"].unitsPerEm != TARGET_UPM:
            scale_upem(cjk, TARGET_UPM)
            cjk.save(str(cjk_subset))
        latin_hhea = latin["hhea"]
        cjk_hhea = cjk["hhea"]
        latin_asc, latin_desc = latin_hhea.ascent, latin_hhea.descent
        cjk_asc, cjk_desc = cjk_hhea.ascent, cjk_hhea.descent

        # 拉丁字体放前面：ASCII 落在低 glyph id，hhea/OS2/name 以它为底，再手动修。
        merged = Merger().merge([str(latin_subset), str(cjk_subset)])

    class _Hhea:
        pass

    latin_hhea_ref = _Hhea()
    latin_hhea_ref.ascent = latin_asc
    latin_hhea_ref.descent = latin_desc
    cjk_hhea_ref = _Hhea()
    cjk_hhea_ref.ascent = cjk_asc
    cjk_hhea_ref.descent = cjk_desc

    fix_metrics(merged, latin_hhea_ref, cjk_hhea_ref)
    fix_name_table(merged)
    strip_glyph_names(merged)
    merged.recalcTimestamp = False
    merged["head"].created = FIXED_TIMESTAMP
    merged["head"].modified = FIXED_TIMESTAMP

    out_path.parent.mkdir(parents=True, exist_ok=True)
    tmp_out = out_path.with_suffix(".ttf.tmp")
    merged.save(str(tmp_out))
    tmp_out.replace(out_path)
    return cjk_chars, latin_chars


def verify(path, chars):
    """自检：每个字符在 cmap 里都要映射到真正的字形（不是 .notdef）。"""
    font = TTFont(str(path))
    cmap = font.getBestCmap()
    missing = []
    for ch in sorted(chars):
        glyph_name = cmap.get(ord(ch))
        if glyph_name is None or glyph_name == ".notdef":
            missing.append(ch)
    if missing:
        sys.stderr.write("缺少字符：%s\n" % "".join(missing))
        sys.stderr.write("码点：%s\n" % " ".join("U+%04X" % ord(ch) for ch in missing))
        sys.exit(1)
    return font, cmap


def main():
    chars, rs_files = collect_source_chars()
    cjk_path = find_font(CJK_FONT_CANDIDATES, " CJK ")
    latin_path = find_font(LATIN_FONT_CANDIDATES, "拉丁")
    cjk_chars, latin_chars = build(cjk_path, latin_path, chars, OUT_PATH)
    font, cmap = verify(OUT_PATH, chars)

    size = OUT_PATH.stat().st_size
    digest = hashlib.sha256(OUT_PATH.read_bytes()).hexdigest()
    print("字体源：")
    print("  CJK  : %s" % cjk_path)
    print("  拉丁 : %s" % latin_path)
    print("扫描源码：%d 个 .rs" % len(rs_files))
    print("字符集：%d 个（CJK %d + 拉丁/符号 %d）"
          % (len(chars), len(cjk_chars), len(latin_chars)))
    print("产物：%s" % OUT_PATH)
    print("  字形数：%d，cmap 条目：%d" % (len(font.getGlyphOrder()), len(cmap)))
    print("  大小：%d 字节（%.1f KB）" % (size, size / 1024.0))
    print("  sha256：%s" % digest)
    print("自检通过：%d 个字符全部有字形" % len(chars))


if __name__ == "__main__":
    main()

