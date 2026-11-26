//! 纯像素绘制原语：面板不引 GUI 框架，控件全部自己画。
//!
//! 坐标约定：除 [`Canvas::blit_alpha`] 外，所有公开方法都收 **逻辑像素**（f32），
//! 由 [`Canvas`] 按 DPI 比例换算成设备像素。这样布局代码只写一套尺寸。

/// 不透明 RGB 颜色。透明度只在具体绘制调用里给出（hover/阴影/文本）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Color {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// `0xRRGGBB` 写法，和 CSS 直觉一致。
    pub const fn hex(v: u32) -> Self {
        Self {
            r: ((v >> 16) & 0xFF) as u8,
            g: ((v >> 8) & 0xFF) as u8,
            b: (v & 0xFF) as u8,
        }
    }
}

/// 逻辑坐标区间 `[lo, hi)` → 设备像素区间 `[start, end)`（像素中心落在区间内的才算）。
///
/// 统一用“像素中心”判定：相邻矩形共用同一条边时不会出现 1px 缝或重叠。
/// 返回值已经裁剪到画布范围内；完全不可见时返回 `None`。
fn pixel_span(lo: f32, hi: f32, limit: u32) -> Option<(i32, i32)> {
    if !lo.is_finite() || !hi.is_finite() || hi <= lo || limit == 0 {
        return None;
    }
    let limit = limit as f32;
    let start = (lo - 0.5).ceil().clamp(-1.0, limit) as i32;
    let end = (hi - 0.5).ceil().clamp(0.0, limit) as i32;
    if end <= start {
        None
    } else {
        Some((start.max(0), end))
    }
}

/// 圆角矩形在某一设备像素行（行中心 `cy`）上的水平区间（设备浮点边界）。
fn rounded_row_span(
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    radius: f32,
    cy: f32,
) -> Option<(f32, f32)> {
    if x1 <= x0 || y1 <= y0 || cy < y0 || cy >= y1 {
        return None;
    }
    let r = radius
        .max(0.0)
        .min((x1 - x0) * 0.5)
        .min((y1 - y0) * 0.5);
    if r <= 0.5 {
        return Some((x0, x1));
    }
    let dy = if cy < y0 + r {
        y0 + r - cy
    } else if cy > y1 - r {
        cy - (y1 - r)
    } else {
        0.0
    };
    if dy <= 0.0 {
        return Some((x0, x1));
    }
    let dx = (r * r - dy * dy).max(0.0).sqrt();
    Some((x0 + r - dx, x1 - r + dx))
}

/// 一块可绘制的 BGRA 像素缓冲（与 X11 ZPIXMAP 的 32 位格式一致）。
pub struct Canvas<'a> {
    pub(crate) buf: &'a mut [u8],
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) scale: f32,
}

impl<'a> Canvas<'a> {
    pub fn new(buf: &'a mut [u8], width: u32, height: u32, scale: f32) -> Self {
        Self {
            buf,
            width,
            height,
            scale,
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// DPI 比例；非法值退化成 1.0（画不出总比 panic 好）。
    fn scale_or_one(&self) -> f32 {
        if self.scale.is_finite() && self.scale > 0.0 {
            self.scale
        } else {
            1.0
        }
    }

    /// 一行里设备像素区间 `[x0, x1)` 的可变切片；越界裁剪，缓冲偏小也不 panic。
    fn row_slice(&mut self, y: i32, x0: i32, x1: i32) -> Option<&mut [u8]> {
        if y < 0 || y as u32 >= self.height {
            return None;
        }
        let limit = self.width as i32;
        let x0 = x0.max(0).min(limit);
        let x1 = x1.max(0).min(limit);
        if x1 <= x0 {
            return None;
        }
        let stride = self.width as usize * 4;
        let start = y as usize * stride + x0 as usize * 4;
        if start >= self.buf.len() {
            return None;
        }
        let end = (start + (x1 - x0) as usize * 4).min(self.buf.len() & !3);
        self.buf.get_mut(start..end)
    }

    /// 不透明填充一行（设备坐标）。
    fn fill_row(&mut self, y: i32, x0: i32, x1: i32, color: Color) {
        let Some(row) = self.row_slice(y, x0, x1) else {
            return;
        };
        for px in row.chunks_exact_mut(4) {
            px[0] = color.b;
            px[1] = color.g;
            px[2] = color.r;
            px[3] = 0xFF;
        }
    }

    /// 半透明（source-over）填充一行（设备坐标），`alpha` 取 0..=255。
    fn blend_row(&mut self, y: i32, x0: i32, x1: i32, color: Color, alpha: u32) {
        if alpha == 0 {
            return;
        }
        if alpha >= 255 {
            self.fill_row(y, x0, x1, color);
            return;
        }
        let Some(row) = self.row_slice(y, x0, x1) else {
            return;
        };
        let inv = 255 - alpha;
        let cr = u32::from(color.r) * alpha;
        let cg = u32::from(color.g) * alpha;
        let cb = u32::from(color.b) * alpha;
        for px in row.chunks_exact_mut(4) {
            px[0] = ((cb + u32::from(px[0]) * inv + 127) / 255) as u8;
            px[1] = ((cg + u32::from(px[1]) * inv + 127) / 255) as u8;
            px[2] = ((cr + u32::from(px[2]) * inv + 127) / 255) as u8;
            px[3] = 0xFF;
        }
    }

    /// 逻辑矩形 → （列区间, 行区间），设备坐标且已裁剪。
    fn dev_span(&self, x: f32, y: f32, w: f32, h: f32) -> Option<((i32, i32), (i32, i32))> {
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        let s = self.scale_or_one();
        let cols = pixel_span(x * s, (x + w) * s, self.width)?;
        let rows = pixel_span(y * s, (y + h) * s, self.height)?;
        Some((cols, rows))
    }

    /// 整屏刷底色（普通绘制都应从它开始）。
    pub fn clear(&mut self, color: Color) {
        for px in self.buf.chunks_exact_mut(4) {
            px[0] = color.b;
            px[1] = color.g;
            px[2] = color.r;
            px[3] = 0xFF;
        }
    }

    /// 轴对齐实心矩形（逻辑坐标；宽高 <= 0 时忽略）。
    pub fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: Color) {
        let Some(((cx0, cx1), (cy0, cy1))) = self.dev_span(x, y, w, h) else {
            return;
        };
        for py in cy0..cy1 {
            self.fill_row(py, cx0, cx1, color);
        }
    }

    /// 半透明覆盖矩形（hover/按压态、卡片阴影都可以用它）。
    pub fn fill_rect_alpha(&mut self, x: f32, y: f32, w: f32, h: f32, color: Color, alpha: f32) {
        let a = (alpha.clamp(0.0, 1.0) * 255.0).round();
        if !(a >= 1.0) {
            return;
        }
        let a = a as u32;
        let Some(((cx0, cx1), (cy0, cy1))) = self.dev_span(x, y, w, h) else {
            return;
        };
        for py in cy0..cy1 {
            self.blend_row(py, cx0, cx1, color, a);
        }
    }

    /// 圆角实心矩形。
    pub fn fill_round_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        color: Color,
    ) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        if !(radius > 0.0) {
            self.fill_rect(x, y, w, h, color);
            return;
        }
        let s = self.scale_or_one();
        let (x0, y0) = (x * s, y * s);
        let (x1, y1) = ((x + w) * s, (y + h) * s);
        let Some((cy0, cy1)) = pixel_span(y0, y1, self.height) else {
            return;
        };
        let r = radius * s;
        for py in cy0..cy1 {
            let cy = py as f32 + 0.5;
            let Some((lo, hi)) = rounded_row_span(x0, y0, x1, y1, r, cy) else {
                continue;
            };
            let Some((cx0, cx1)) = pixel_span(lo, hi, self.width) else {
                continue;
            };
            self.fill_row(py, cx0, cx1, color);
        }
    }

    /// 圆角描边矩形（1~2 逻辑像素的边框）。
    pub fn stroke_round_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        thickness: f32,
        color: Color,
    ) {
        if w <= 0.0 || h <= 0.0 || !(thickness > 0.0) {
            return;
        }
        let s = self.scale_or_one();
        let t = thickness * s;
        let (x0, y0) = (x * s, y * s);
        let (x1, y1) = ((x + w) * s, (y + h) * s);
        if x1 - x0 <= 2.0 * t || y1 - y0 <= 2.0 * t {
            // 线宽把整块吃掉了：退化成实心矩形，免得画出一块空洞。
            self.fill_rect(x, y, w, h, color);
            return;
        }
        let r_out = radius
            .max(0.0)
            .min((x1 - x0) * 0.5)
            .min((y1 - y0) * 0.5);
        let r_in = (r_out - t).max(0.0);
        let (ix0, iy0, ix1, iy1) = (x0 + t, y0 + t, x1 - t, y1 - t);
        let Some((cy0, cy1)) = pixel_span(y0, y1, self.height) else {
            return;
        };
        for py in cy0..cy1 {
            let cy = py as f32 + 0.5;
            let Some((ol, oh)) = rounded_row_span(x0, y0, x1, y1, r_out, cy) else {
                continue;
            };
            let Some((oc0, oc1)) = pixel_span(ol, oh, self.width) else {
                continue;
            };
            let inner = rounded_row_span(ix0, iy0, ix1, iy1, r_in, cy)
                .and_then(|(il, ih)| pixel_span(il, ih, self.width));
            match inner {
                Some((ic0, ic1)) => {
                    if ic0 > oc0 {
                        self.fill_row(py, oc0, ic0.min(oc1), color);
                    }
                    if ic1 < oc1 {
                        self.fill_row(py, ic1.max(oc0), oc1, color);
                    }
                }
                None => self.fill_row(py, oc0, oc1, color),
            }
        }
    }

    /// 实心圆（圆角端点/单选点用）。
    pub fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, color: Color) {
        if !(r > 0.0) || !cx.is_finite() || !cy.is_finite() {
            return;
        }
        let s = self.scale_or_one();
        let (cx, cy, r) = (cx * s, cy * s, r * s);
        let Some((py0, py1)) = pixel_span(cy - r, cy + r, self.height) else {
            return;
        };
        for py in py0..py1 {
            let dy = py as f32 + 0.5 - cy;
            let d2 = r * r - dy * dy;
            if d2 <= 0.0 {
                continue;
            }
            let dx = d2.sqrt();
            if let Some((px0, px1)) = pixel_span(cx - dx, cx + dx, self.width) {
                self.fill_row(py, px0, px1, color);
            }
        }
    }

    /// 把一张 8 位 alpha 掩码按颜色合成到画布上。**设备像素坐标**（文本渲染用）。
    pub fn blit_alpha(&mut self, x: i32, y: i32, w: u32, h: u32, alpha: &[u8], color: Color) {
        if w == 0 || h == 0 {
            return;
        }
        if alpha.len() < w as usize * h as usize {
            return;
        }
        let (x, y, w, h) = (i64::from(x), i64::from(y), i64::from(w), i64::from(h));
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(i64::from(self.width));
        let y1 = (y + h).min(i64::from(self.height));
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        for py in y0..y1 {
            let a_row = (py - y) as usize * w as usize;
            for px in x0..x1 {
                let a = u32::from(alpha[a_row + (px - x) as usize]);
                if a == 0 {
                    continue;
                }
                let idx = (py as usize * self.width as usize + px as usize) * 4;
                let Some(dst) = self.buf.get_mut(idx..idx + 4) else {
                    continue;
                };
                if a >= 255 {
                    dst[0] = color.b;
                    dst[1] = color.g;
                    dst[2] = color.r;
                } else {
                    let inv = 255 - a;
                    dst[0] = ((u32::from(color.b) * a + u32::from(dst[0]) * inv + 127) / 255) as u8;
                    dst[1] = ((u32::from(color.g) * a + u32::from(dst[1]) * inv + 127) / 255) as u8;
                    dst[2] = ((u32::from(color.r) * a + u32::from(dst[2]) * inv + 127) / 255) as u8;
                }
                dst[3] = 0xFF;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: u32 = 32;
    const H: u32 = 24;

    const BLACK: Color = Color::new(0, 0, 0);
    const WHITE: Color = Color::new(255, 255, 255);
    const RED: Color = Color::new(255, 0, 0);
    const GREEN: Color = Color::new(0, 255, 0);
    const BLUE: Color = Color::new(0, 0, 255);

    fn blank() -> Vec<u8> {
        vec![0u8; (W * H * 4) as usize]
    }

    fn pixel(buf: &[u8], x: u32, y: u32) -> Color {
        let i = ((y * W + x) * 4) as usize;
        Color::new(buf[i + 2], buf[i + 1], buf[i])
    }

    fn alpha_at(buf: &[u8], x: u32, y: u32) -> u8 {
        buf[((y * W + x) * 4 + 3) as usize]
    }

    #[test]
    fn clear_fills_whole_buffer_in_bgra() {
        let mut buf = blank();
        {
            let mut c = Canvas::new(&mut buf, W, H, 1.0);
            c.clear(RED);
        }
        assert_eq!(pixel(&buf, 0, 0), RED);
        assert_eq!(pixel(&buf, W - 1, H - 1), RED);
        assert_eq!(&buf[0..4], &[0, 0, 255, 255]);
        assert_eq!(alpha_at(&buf, 0, 0), 255);
    }

    #[test]
    fn fill_rect_uses_exact_bounds() {
        let mut buf = blank();
        {
            let mut c = Canvas::new(&mut buf, W, H, 1.0);
            c.clear(BLACK);
            c.fill_rect(2.0, 3.0, 4.0, 5.0, RED);
        }
        assert_eq!(pixel(&buf, 2, 3), RED);
        assert_eq!(pixel(&buf, 5, 7), RED);
        assert_eq!(pixel(&buf, 1, 3), BLACK);
        assert_eq!(pixel(&buf, 6, 3), BLACK);
        assert_eq!(pixel(&buf, 2, 2), BLACK);
        assert_eq!(pixel(&buf, 2, 8), BLACK);
    }

    #[test]
    fn fill_rect_honours_dpi_scale() {
        let mut buf = blank();
        {
            let mut c = Canvas::new(&mut buf, W, H, 2.0);
            c.clear(BLACK);
            // 逻辑 (1,1,2,2) → 设备 (2,2)..(6,6)
            c.fill_rect(1.0, 1.0, 2.0, 2.0, GREEN);
        }
        assert_eq!(pixel(&buf, 2, 2), GREEN);
        assert_eq!(pixel(&buf, 5, 5), GREEN);
        assert_eq!(pixel(&buf, 1, 1), BLACK);
        assert_eq!(pixel(&buf, 6, 2), BLACK);
        assert_eq!(pixel(&buf, 2, 6), BLACK);
    }

    #[test]
    fn fill_rect_clips_to_canvas() {
        let mut buf = blank();
        {
            let mut c = Canvas::new(&mut buf, W, H, 1.0);
            c.clear(BLACK);
            c.fill_rect(-5.0, -5.0, 10.0, 10.0, RED);
            c.fill_rect(W as f32 - 2.0, H as f32 - 2.0, 10.0, 10.0, BLUE);
            c.fill_rect(-100.0, 0.0, 10.0, 10.0, GREEN);
            c.fill_rect(0.0, 0.0, 0.0, 10.0, GREEN);
            c.fill_rect(0.0, 0.0, 10.0, -1.0, GREEN);
        }
        assert_eq!(pixel(&buf, 0, 0), RED);
        assert_eq!(pixel(&buf, 4, 4), RED);
        assert_eq!(pixel(&buf, 5, 0), BLACK);
        assert_eq!(pixel(&buf, 0, 5), BLACK);
        assert_eq!(pixel(&buf, W - 1, H - 1), BLUE);
        assert_eq!(pixel(&buf, W - 2, H - 2), BLUE);
        assert!((0..H).all(|y| (0..W).all(|x| pixel(&buf, x, y) != GREEN)));
    }

    #[test]
    fn alpha_blend_is_source_over() {
        let mut buf = blank();
        {
            let mut c = Canvas::new(&mut buf, W, H, 1.0);
            c.clear(WHITE);
            c.fill_rect_alpha(0.0, 0.0, 2.0, 2.0, BLACK, 0.5);
            c.fill_rect_alpha(4.0, 0.0, 2.0, 2.0, BLACK, 0.0);
            c.fill_rect_alpha(8.0, 0.0, 2.0, 2.0, RED, 1.0);
        }
        // alpha 0.5 → 128/255，黑盖白：255*127/255 = 127
        assert_eq!(pixel(&buf, 0, 0), Color::new(127, 127, 127));
        assert_eq!(pixel(&buf, 1, 1), Color::new(127, 127, 127));
        assert_eq!(pixel(&buf, 4, 0), WHITE);
        assert_eq!(pixel(&buf, 8, 0), RED);
        assert_eq!(alpha_at(&buf, 0, 0), 255);
    }

    #[test]
    fn round_rect_has_transparent_corners() {
        let mut buf = blank();
        {
            let mut c = Canvas::new(&mut buf, W, H, 1.0);
            c.clear(BLACK);
            c.fill_round_rect(0.0, 0.0, 20.0, 20.0, 8.0, GREEN);
        }
        assert_eq!(pixel(&buf, 0, 0), BLACK);
        assert_eq!(pixel(&buf, 1, 1), BLACK);
        assert_eq!(pixel(&buf, 10, 0), GREEN);
        assert_eq!(pixel(&buf, 10, 19), GREEN);
        assert_eq!(pixel(&buf, 0, 10), GREEN);
        assert_eq!(pixel(&buf, 19, 10), GREEN);
        assert_eq!(pixel(&buf, 10, 10), GREEN);
        assert_eq!(pixel(&buf, 19, 19), BLACK);
        assert_eq!(pixel(&buf, 20, 10), BLACK);
        assert_eq!(pixel(&buf, 0, 20), BLACK);
    }

    #[test]
    fn round_rect_radius_zero_is_plain_rect() {
        let mut buf = blank();
        {
            let mut c = Canvas::new(&mut buf, W, H, 1.0);
            c.clear(BLACK);
            c.fill_round_rect(2.0, 2.0, 6.0, 6.0, 0.0, GREEN);
        }
        assert_eq!(pixel(&buf, 2, 2), GREEN);
        assert_eq!(pixel(&buf, 7, 7), GREEN);
        assert_eq!(pixel(&buf, 1, 2), BLACK);
        assert_eq!(pixel(&buf, 8, 8), BLACK);
    }

    #[test]
    fn stroke_round_rect_draws_border_only() {
        let mut buf = blank();
        {
            let mut c = Canvas::new(&mut buf, W, H, 1.0);
            c.clear(BLACK);
            c.stroke_round_rect(2.0, 2.0, 20.0, 16.0, 6.0, 2.0, BLUE);
        }
        assert_eq!(pixel(&buf, 10, 2), BLUE);
        assert_eq!(pixel(&buf, 10, 3), BLUE);
        assert_eq!(pixel(&buf, 10, 4), BLACK);
        assert_eq!(pixel(&buf, 10, 10), BLACK);
        assert_eq!(pixel(&buf, 2, 10), BLUE);
        assert_eq!(pixel(&buf, 3, 10), BLUE);
        assert_eq!(pixel(&buf, 5, 10), BLACK);
        assert_eq!(pixel(&buf, 10, 16), BLUE);
        assert_eq!(pixel(&buf, 10, 17), BLUE);
        assert_eq!(pixel(&buf, 1, 10), BLACK);
        assert_eq!(pixel(&buf, 2, 2), BLACK);
    }

    #[test]
    fn circle_center_and_edges() {
        let mut buf = blank();
        {
            let mut c = Canvas::new(&mut buf, W, H, 1.0);
            c.clear(BLACK);
            c.fill_circle(10.0, 10.0, 6.0, RED);
        }
        assert_eq!(pixel(&buf, 10, 10), RED);
        assert_eq!(pixel(&buf, 10, 4), RED);
        assert_eq!(pixel(&buf, 10, 3), BLACK);
        assert_eq!(pixel(&buf, 4, 10), RED);
        assert_eq!(pixel(&buf, 3, 10), BLACK);
        assert_eq!(pixel(&buf, 16, 10), BLACK);
        assert_eq!(pixel(&buf, 5, 5), BLACK);
    }

    #[test]
    fn blit_alpha_composites_mask_with_color() {
        let mut buf = blank();
        {
            let mut c = Canvas::new(&mut buf, W, H, 1.0);
            c.clear(WHITE);
            // 3x2 掩码：0=不动，255=全替换，128=半透明
            let mask = [0u8, 255, 128, 255, 0, 255];
            c.blit_alpha(1, 1, 3, 2, &mask, RED);
            // 负坐标裁剪：只留下 (0,5) 一个像素（掩码第 2 列）
            c.blit_alpha(-1, 5, 2, 1, &[255, 255], BLUE);
            // 掩码太短：直接忽略，不能越界 panic
            c.blit_alpha(0, 10, 2, 2, &[255], GREEN);
        }
        assert_eq!(pixel(&buf, 1, 1), WHITE);
        assert_eq!(pixel(&buf, 2, 1), RED);
        assert_eq!(pixel(&buf, 3, 1), Color::new(255, 127, 127));
        assert_eq!(pixel(&buf, 1, 2), RED);
        assert_eq!(pixel(&buf, 2, 2), WHITE);
        assert_eq!(pixel(&buf, 3, 2), RED);
        assert_eq!(pixel(&buf, 0, 5), BLUE);
        assert_eq!(pixel(&buf, 1, 5), WHITE);
        assert_eq!(pixel(&buf, 0, 10), WHITE);
    }

    #[test]
    fn shapes_tolerate_tiny_and_invalid_buffers() {
        let mut tiny = vec![0u8; 4];
        {
            let mut c = Canvas::new(&mut tiny, 8, 8, 1.0);
            c.clear(RED);
            c.fill_rect(0.0, 0.0, 8.0, 8.0, GREEN);
            c.fill_round_rect(0.0, 0.0, 8.0, 8.0, 3.0, BLUE);
            c.fill_circle(4.0, 4.0, 3.0, RED);
            c.blit_alpha(0, 0, 2, 2, &[255, 255, 255, 255], BLUE);
        }
        let mut empty: Vec<u8> = Vec::new();
        {
            let mut c = Canvas::new(&mut empty, 8, 8, 1.0);
            c.clear(RED);
            c.fill_rect(0.0, 0.0, 8.0, 8.0, GREEN);
        }
        let mut nan_buf = blank();
        {
            let mut c = Canvas::new(&mut nan_buf, W, H, f32::NAN);
            c.fill_rect(0.0, 0.0, 4.0, 4.0, GREEN);
            c.fill_round_rect(f32::NAN, 0.0, 4.0, 4.0, 2.0, BLUE);
            c.fill_circle(f32::NAN, 0.0, 2.0, RED);
        }
    }
}
