//! 中文字体渲染：内嵌子集字体 + 字形缓存 + 排版。
//!
//! 为什么内嵌：面板要显示中文，而系统字体（Noto/文泉驿）不保证存在，
//! CFF 轮廓（Noto CJK 的 .ttc）fontdue 也解析不了。子集字体只有一百多 KB，
//! 覆盖面板用到的全部字符（脚本 scripts/gen_panel_font.py 扫描源码生成），
//! 不依赖运行环境。
//!
//! 字体来源：Droid Sans Fallback（CJK，Apache-2.0）子集 + DejaVu Sans（ASCII/
//! 西文符号，Bitstream Vera 许可）子集合并后的 TTF；Droid Sans Fallback 本身没有
//! ASCII 字形，所以必须带一套拉丁字体。版权说明见 assets/LICENSE-DroidSansFallback.txt。

use std::collections::HashMap;

use crate::draw::{Canvas, Color};

/// 内嵌子集字体（`scripts/gen_panel_font.py` 生成）。
const EMBEDDED_FONT: &[u8] = include_bytes!("../assets/panel-font.ttf");

/// 内嵌字体损坏时的系统字体兜底（按顺序尝试；TTC 用第 0 个 face）。
const SYSTEM_FONT_PATHS: &[&str] = &[
    "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
    "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
];

/// 子集里没有的字符用它顶替（ASCII 一定在子集里，不会连环缺字）。
const FALLBACK_GLYPH: char = '?';

/// 字体没有 hhea 度量时的行高兜底比例。
const FALLBACK_LINE_RATIO: f32 = 1.35;

/// 文本样式（字号是逻辑像素）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextStyle {
    pub size: f32,
    pub color: Color,
    pub bold: bool,
}

impl TextStyle {
    pub const fn new(size: f32, color: Color) -> Self {
        Self {
            size,
            color,
            bold: false,
        }
    }

    pub const fn bold(mut self) -> Self {
        self.bold = true;
        self
    }
}

/// 一个已光栅化的字形（alpha 掩码，设备像素）。
struct Glyph {
    /// 水平步进（设备像素）。
    advance: f32,
    width: u32,
    height: u32,
    /// 位图左边相对笔位置（设备像素，可为负）。
    left: i32,
    /// 位图顶端相对基线的向上偏移（fontdue 的 `ymin + height`，设备像素）。
    top: i32,
    alpha: Vec<u8>,
}

/// 字体 + 字形缓存。字号/样式变化很频繁，缓存按 (char, 设备像素, 粗体)。
pub struct TextRenderer {
    font: fontdue::Font,
    cache: HashMap<(char, u32, bool), Glyph>,
    /// 字体自身的行高比例（ascent - descent + line_gap），用于布局兜底
    line_gap: f32,
}

impl TextRenderer {
    /// 加载内嵌子集字体；损坏时尝试系统 TTF（Droid/文泉驿/DejaVu）兜底。
    pub fn new() -> Result<Self, String> {
        match Self::load(EMBEDDED_FONT) {
            Ok(font) => Ok(Self::with_font(font)),
            Err(embedded_err) => {
                let mut tried = vec![format!("内嵌 assets/panel-font.ttf：{embedded_err}")];
                for path in SYSTEM_FONT_PATHS {
                    match std::fs::read(path) {
                        Ok(bytes) => match Self::load(&bytes) {
                            Ok(font) => {
                                log::warn!("内嵌字体不可用（{embedded_err}），改用系统字体 {path}");
                                return Ok(Self::with_font(font));
                            }
                            Err(err) => tried.push(format!("{path}：{err}")),
                        },
                        Err(err) => tried.push(format!("{path}：{err}")),
                    }
                }
                Err(format!(
                    "加载中文字体失败（内嵌子集损坏，系统字体兜底也不可用）：{}",
                    tried.join("；")
                ))
            }
        }
    }

    fn load(bytes: &[u8]) -> Result<fontdue::Font, String> {
        fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default())
            .map_err(|e| e.to_string())
    }

    fn with_font(font: fontdue::Font) -> Self {
        let line_gap = font
            .horizontal_line_metrics(100.0)
            .map(|m| m.new_line_size / 100.0)
            .filter(|ratio| ratio.is_finite() && *ratio > 0.5 && *ratio < 3.0)
            .unwrap_or(FALLBACK_LINE_RATIO);
        Self {
            font,
            cache: HashMap::new(),
            line_gap,
        }
    }

    /// 行高（逻辑像素）。
    pub fn line_height(&self, size: f32) -> f32 {
        let size = size.max(0.0);
        match self.font.horizontal_line_metrics(size) {
            Some(metrics) if metrics.new_line_size > 0.0 => metrics.new_line_size,
            _ => size * self.line_gap,
        }
    }

    /// 单行文本宽度（逻辑像素，不做 DPI 换算；`size` 就是逻辑字号）。
    pub fn measure(&mut self, text: &str, style: &TextStyle) -> f32 {
        let px = style.size.max(0.001);
        text.chars().map(|ch| self.advance(ch, px)).sum()
    }

    /// 画一行文本：`x` 是左边，`y` 是行框顶部（不是基线）。
    /// 返回文本结束的 x（方便同一行拼后续内容）。
    pub fn draw(
        &mut self,
        canvas: &mut Canvas,
        x: f32,
        y: f32,
        text: &str,
        style: &TextStyle,
    ) -> f32 {
        let scale = canvas.scale();
        if !scale.is_finite() || scale <= 0.0 {
            return x;
        }
        let device_px = ((style.size * scale).round() as i32).max(1) as u32;
        let baseline = (y * scale + self.ascent_device(device_px)).round() as i32;
        let x_device = x * scale;
        let mut cursor = 0.0f32; // 设备像素
        for ch in text.chars() {
            if ch == '\n' || ch == '\r' {
                continue;
            }
            let glyph = self.glyph(ch, device_px, style.bold);
            if glyph.width > 0 && glyph.height > 0 {
                let covered = glyph.alpha.len() == (glyph.width as usize) * (glyph.height as usize);
                if covered {
                    let left = (x_device + cursor).round() as i32 + glyph.left;
                    let top = baseline - glyph.top;
                    canvas.blit_alpha(
                        left,
                        top,
                        glyph.width,
                        glyph.height,
                        &glyph.alpha,
                        style.color,
                    );
                    if style.bold {
                        // faux bold：同一字形往右再来一次（字宽不变，避免布局跳动）
                        canvas.blit_alpha(
                            left + 1,
                            top,
                            glyph.width,
                            glyph.height,
                            &glyph.alpha,
                            style.color,
                        );
                    }
                }
            }
            cursor += glyph.advance;
        }
        x + cursor / scale
    }

    /// 按最大宽度折行。中文按字断，英文尽量按单词断；保留原文里的 \n。
    pub fn wrap(&mut self, text: &str, style: &TextStyle, max_width: f32) -> Vec<String> {
        if !max_width.is_finite() || max_width <= 0.0 {
            // 宽度无效时至少把原文按行还回去（不做任何折行）。
            return text.split('\n').map(|line| line.to_string()).collect();
        }
        let mut out = Vec::new();
        for line in text.split('\n') {
            out.extend(self.wrap_line(line, style, max_width));
        }
        if out.is_empty() {
            out.push(String::new());
        }
        out
    }

    /// 画多行文本（自动折行、限制行数），返回实际占用的高度（逻辑像素）。
    pub fn draw_wrapped(
        &mut self,
        canvas: &mut Canvas,
        x: f32,
        y: f32,
        max_width: f32,
        max_lines: usize,
        text: &str,
        style: &TextStyle,
    ) -> f32 {
        if text.is_empty() || max_lines == 0 {
            return 0.0;
        }
        let line_h = self.line_height(style.size);
        let mut lines = self.wrap(text, style, max_width);
        if lines.len() > max_lines {
            lines.truncate(max_lines);
            if let Some(last) = lines.last_mut() {
                let mut kept = std::mem::take(last);
                while !kept.is_empty() {
                    let mut probe = kept.clone();
                    probe.push('…');
                    if self.measure(&probe, style) <= max_width {
                        break;
                    }
                    kept.pop();
                }
                kept.push('…');
                *last = kept;
            }
        }
        for (i, line) in lines.iter().enumerate() {
            self.draw(canvas, x, y + i as f32 * line_h, line, style);
        }
        line_h * lines.len() as f32
    }

    // ─────────────────────────── 内部实现 ───────────────────────────

    /// 字体的 ascent（设备像素）。
    fn ascent_device(&self, device_px: u32) -> f32 {
        self.font
            .horizontal_line_metrics(device_px as f32)
            .map(|metrics| metrics.ascent)
            .unwrap_or(device_px as f32 * 0.8)
    }

    /// 单个字符的步进（逻辑像素）；换行符不占宽，缺字按 '?' 计。
    fn advance(&self, ch: char, px: f32) -> f32 {
        if ch == '\n' || ch == '\r' {
            return 0.0;
        }
        self.font.metrics(self.resolve(ch), px).advance_width
    }

    /// 子集里没有的字形统一用 '?' 顶替，保证不 panic。
    fn resolve(&self, ch: char) -> char {
        if self.font.has_glyph(ch) {
            ch
        } else {
            FALLBACK_GLYPH
        }
    }

    /// 取字形（按需光栅化并缓存）。
    fn glyph(&mut self, ch: char, device_px: u32, bold: bool) -> &Glyph {
        let key = (ch, device_px, bold);
        if !self.cache.contains_key(&key) {
            let resolved = self.resolve(ch);
            let (metrics, bitmap) = self.font.rasterize(resolved, device_px as f32);
            let glyph = Glyph {
                advance: metrics.advance_width,
                width: metrics.width as u32,
                height: metrics.height as u32,
                left: metrics.xmin,
                top: metrics.ymin + metrics.height as i32,
                alpha: bitmap,
            };
            self.cache.insert(key, glyph);
        }
        self.cache.get(&key).expect("字形缓存刚刚插入")
    }

    /// 折一行（不含 \n）：ASCII 尽量按空格断，非 ASCII 按单字断。
    fn wrap_line(&mut self, line: &str, style: &TextStyle, max_width: f32) -> Vec<String> {
        if line.is_empty() {
            return vec![String::new()];
        }
        let px = style.size.max(0.001);

        // 1) 切成断行单位：ASCII 连续串算一个单词，其它字符（含中文）逐字。
        let mut tokens: Vec<(bool, String)> = Vec::new(); // (前面是否有空格, 文本)
        let mut word = String::new();
        let mut pending_space = false;
        for ch in line.chars() {
            if ch == ' ' || ch == '\t' || ch == '\r' {
                if !word.is_empty() {
                    tokens.push((pending_space, std::mem::take(&mut word)));
                }
                pending_space = true;
            } else if ch.is_ascii() {
                word.push(ch);
            } else {
                if !word.is_empty() {
                    tokens.push((pending_space, std::mem::take(&mut word)));
                    pending_space = false;
                }
                tokens.push((pending_space, ch.to_string()));
                pending_space = false;
            }
        }
        if !word.is_empty() {
            tokens.push((pending_space, word));
        }
        if tokens.is_empty() {
            return vec![String::new()];
        }

        // 2) 比整行还宽的单词按字符拆开，保证行长不超过 max_width。
        let mut units: Vec<(bool, String)> = Vec::new();
        for (need_space, token) in tokens {
            let width: f32 = token.chars().map(|ch| self.advance(ch, px)).sum();
            if width > max_width && token.chars().count() > 1 {
                for (i, ch) in token.chars().enumerate() {
                    units.push((need_space && i == 0, ch.to_string()));
                }
            } else {
                units.push((need_space, token));
            }
        }

        // 3) 贪心装箱：放不下就换行，换行处丢掉空格。
        let mut out = Vec::new();
        let mut cur = String::new();
        let mut cur_w = 0.0f32;
        for (need_space, token) in units {
            let width: f32 = token.chars().map(|ch| self.advance(ch, px)).sum();
            let sep = if cur.is_empty() || !need_space {
                0.0
            } else {
                self.advance(' ', px)
            };
            if !cur.is_empty() && cur_w + sep + width > max_width {
                out.push(std::mem::take(&mut cur));
                cur_w = 0.0;
                // 新行行首不放空格：cur 为空，下面不会再补 sep。
            }
            if !cur.is_empty() && need_space {
                cur.push(' ');
                cur_w += sep;
            }
            cur.push_str(&token);
            cur_w += width;
        }
        if !cur.is_empty() {
            out.push(cur);
        }
        if out.is_empty() {
            out.push(String::new());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn renderer() -> TextRenderer {
        TextRenderer::new().expect("内嵌字体应当能正常加载")
    }

    fn style(size: f32) -> TextStyle {
        TextStyle::new(size, Color::hex(0xFFFFFF))
    }

    /// 面板当前的代表性文案（每条都能在 panel.rs 里找到）。
    const PANEL_TEXTS: &[&str] = &[
        "远程控制服务",
        "本机允许被远程控制",
        "远程控制其他电脑",
        "正在被远程控制",
        "允许远程接入",
        "重启服务",
        "暂停服务",
        "要连接的对方地址，例如 192.168.1.10:7805",
        "关闭窗口后服务继续在后台运行；再次打开面板可回到这里。",
        "已连接（yanfa2:17800）",
        "服务运行中",
        "✓",
        "…—·“”‘’",
        "0123456789.:/-_",
    ];

    #[test]
    fn embedded_font_parses_and_covers_panel_texts() {
        let r = renderer();
        assert!(r.font.units_per_em() > 0.0, "字体应当有 units_per_em");
        assert!(r.font.has_glyph('A'), "ASCII 应当有字形");
        for text in PANEL_TEXTS {
            for ch in text.chars() {
                if ch == ' ' {
                    continue;
                }
                assert!(
                    r.font.has_glyph(ch),
                    "内嵌字体缺字形 {ch:?}（U+{:04X}，出现在 {text:?}）",
                    ch as u32
                );
            }
        }
    }

    #[test]
    fn embedded_font_covers_all_panel_source_chars() {
        // 面板源码（含注释）里出现的每个非 ASCII 字符都必须有字形；缺了说明改了
        // 文案但没重跑 `python3 scripts/gen_panel_font.py`。
        let r = renderer();
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut chars = std::collections::BTreeSet::new();
        let mut stack = vec![src_dir];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("读面板源码目录") {
                let path = entry.expect("目录项").path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                    let text = std::fs::read_to_string(&path).expect("读 .rs 源文件");
                    chars.extend(text.chars().filter(|ch| !ch.is_ascii()));
                }
            }
        }
        assert!(
            chars.len() > 20,
            "面板源码应当有一批中文（实际 {}）",
            chars.len()
        );
        let missing: String = chars
            .iter()
            .copied()
            .filter(|ch| !r.font.has_glyph(*ch))
            .collect();
        assert!(
            missing.is_empty(),
            "内嵌字体缺字形 {missing:?}；改了面板文案请重跑 python3 scripts/gen_panel_font.py"
        );
    }

    #[test]
    fn measure_is_proportional_to_size() {
        let mut r = renderer();
        let st = style(14.0);
        let text = "远程控制服务";
        let n = text.chars().count() as f32;
        let width = r.measure(text, &st);
        assert!(
            (width - st.size * n).abs() < st.size * 0.2,
            "中文宽度应≈size*字数：size={} n={n} measure={width}",
            st.size
        );
        // 同字号下 ASCII 比中文窄；字号翻倍宽度也翻倍。
        assert!(r.measure("abc", &st) < width);
        let big = r.measure(text, &style(28.0));
        assert!(
            (big - width * 2.0).abs() < 1.0,
            "字号翻倍宽度应翻倍：{width} -> {big}"
        );
        assert_eq!(r.measure("", &st), 0.0);
    }

    #[test]
    fn line_height_follows_font_metrics() {
        let r = renderer();
        let lh = r.line_height(14.0);
        assert!(lh >= 14.0 && lh <= 14.0 * 1.6, "14px 行高不合理：{lh}");
        let lh2 = r.line_height(28.0);
        assert!(
            (lh2 - lh * 2.0).abs() < 1.0,
            "行高应当与字号成正比：{lh} / {lh2}"
        );
    }

    #[test]
    fn wrap_respects_max_width_and_keeps_content() {
        let mut r = renderer();
        let st = style(13.0);
        let text = "允许远程接入的设备会在本机显示通知，请确认对方身份后再手动允许。这里再补一句比较长的中文，用来触发折行。"
            .to_string();
        let max_width = 200.0;
        let lines = r.wrap(&text, &st, max_width);
        assert!(lines.len() > 1, "长文本应当折行：{lines:?}");
        for line in &lines {
            assert!(
                !line.starts_with(' ') && !line.ends_with(' '),
                "行首尾不该有空格：{line:?}"
            );
            let width = r.measure(line, &st);
            assert!(
                width <= max_width + 0.01,
                "行宽 {width} 超过 {max_width}：{line:?}"
            );
        }
        // 折行只丢换行处的空格，文字内容一点不能少。
        let joined: String = lines
            .concat()
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .collect();
        let origin: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
        assert_eq!(joined, origin);
    }

    #[test]
    fn wrap_breaks_ascii_at_spaces() {
        let mut r = renderer();
        let st = style(13.0);
        let width = r.measure("hello world", &st);
        let lines = r.wrap("hello world foo bar", &st, width + 1.0);
        assert_eq!(
            lines[0], "hello world",
            "ASCII 应当尽量在空格处断：{lines:?}"
        );
        assert_eq!(lines[1], "foo bar");
    }

    #[test]
    fn wrap_handles_newlines_and_degenerate_widths() {
        let mut r = renderer();
        let st = style(13.0);
        assert_eq!(
            r.wrap("第一行\n第二行", &st, 500.0),
            vec!["第一行", "第二行"]
        );
        // 连续换行保留空行
        assert_eq!(
            r.wrap("第一行\n\n第三行", &st, 500.0),
            vec!["第一行", "", "第三行"]
        );
        assert_eq!(r.wrap("", &st, 100.0), vec![String::new()]);
        // max_width<=0 原样按行返回，至少不丢原文
        assert_eq!(r.wrap("中文abc", &st, 0.0), vec!["中文abc"]);
        assert_eq!(r.wrap("a\nb", &st, -5.0), vec!["a", "b"]);
    }

    #[test]
    fn wrap_splits_overlong_ascii_word() {
        let mut r = renderer();
        let st = style(13.0);
        let word = "supercalifragilisticexpialidocious";
        let max_width = 60.0;
        let lines = r.wrap(word, &st, max_width);
        assert!(lines.len() > 1);
        for line in &lines {
            assert!(
                r.measure(line, &st) <= max_width + 0.01,
                "行宽超限：{line:?}"
            );
        }
        assert_eq!(lines.concat(), word);
    }

    #[test]
    fn missing_glyph_falls_back_to_question_mark() {
        let mut r = renderer();
        let unknown = '\u{1F600}'; // U+1F600（emoji）：不可能在面板子集里
        assert!(!r.font.has_glyph(unknown), "测试字符不该在子集里");
        assert!(r.font.has_glyph(FALLBACK_GLYPH));
        let question_advance = r.font.metrics(FALLBACK_GLYPH, 16.0).advance_width;
        let advance = {
            let glyph = r.glyph(unknown, 16, false);
            glyph.advance
        };
        assert_eq!(advance, question_advance, "缺字形应当按 ? 的步进布局");
        assert_eq!(r.cache.len(), 1, "同一 (char, px, bold) 只光栅化一次");
        let _ = r.glyph(unknown, 16, false);
        assert_eq!(r.cache.len(), 1, "字形缓存应当命中");
        // 粗体是单独的缓存项（faux bold 用同一张位图）
        let _ = r.glyph(unknown, 16, true);
        assert_eq!(r.cache.len(), 2);
    }

    #[test]
    fn draw_and_draw_wrapped_write_pixels() {
        let mut r = renderer();
        let st = style(16.0);
        let mut buf = vec![0u8; 240 * 48 * 4];
        {
            let mut canvas = Canvas::new(&mut buf, 240, 48, 1.0);
            let end = r.draw(&mut canvas, 4.0, 4.0, "远程控制服务", &st);
            assert!(end > 4.0, "draw 应当返回文本右端 x");
        }
        assert!(buf.iter().any(|byte| *byte != 0), "应当画出了像素");

        let mut buf2 = vec![0u8; 240 * 240 * 4];
        {
            let mut canvas = Canvas::new(&mut buf2, 240, 240, 1.0);
            let height = r.draw_wrapped(
                &mut canvas,
                4.0,
                4.0,
                120.0,
                3,
                "关闭窗口后服务继续在后台运行；再次打开面板可回到这里。",
                &st,
            );
            assert!(height > 0.0);
        }
        assert!(buf2.iter().any(|byte| *byte != 0), "折行文本应当画出了像素");
    }
}
