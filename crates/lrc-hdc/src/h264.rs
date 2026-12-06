//! H.264 Annex-B 工具：NAL 扫描、参数集/关键帧判定、SPS 解析（宽高/旋转跟随）。
//!
//! 规范 §4.2：收到 SPS/PPS 变化（旋转/分辨率变化）时 MUST 重建解码器，并按新宽高
//! 更新窗口与坐标映射。所以这里必须能独立解析 SPS 的显示尺寸（不依赖 ffmpeg 解码器）。

/// 一个 NAL 单元（含 Annex-B 起始码）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NalUnit<'a> {
    pub nal_type: u8,
    /// 含起始码的原始字节。
    pub bytes: &'a [u8],
}

/// SPS 解析结果（宽高为裁剪后的显示尺寸）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpsInfo {
    pub width: u32,
    pub height: u32,
    pub profile_idc: u8,
    pub level_idc: u8,
}

/// 把 Annex-B 字节流切成 NAL（保留起始码）。
pub fn split_nals(data: &[u8]) -> Vec<NalUnit<'_>> {
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut current_start: Option<usize> = None;
    let mut current_type: u8 = 0;
    while i + 2 < data.len() {
        let start_len = if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            Some(3usize)
        } else if i + 3 < data.len() && data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 0 && data[i + 3] == 1 {
            Some(4usize)
        } else {
            None
        };
        if let Some(len) = start_len {
            if let Some(st) = current_start {
                out.push(NalUnit {
                    nal_type: current_type,
                    bytes: &data[st..i],
                });
            }
            let nal_pos = i + len;
            if nal_pos >= data.len() {
                current_start = None;
                break;
            }
            current_start = Some(i);
            current_type = data[nal_pos] & 0x1f;
            i = nal_pos + 1;
        } else {
            i += 1;
        }
    }
    if let Some(st) = current_start {
        if st < data.len() {
            out.push(NalUnit {
                nal_type: current_type,
                bytes: &data[st..],
            });
        }
    }
    out
}

/// 是否只含参数集（SPS/PPS）而不含 VCL。
pub fn is_parameter_sets(data: &[u8]) -> bool {
    let mut has_params = false;
    for nal in split_nals(data) {
        match nal.nal_type {
            1 | 5 => return false,
            7 | 8 => has_params = true,
            _ => {}
        }
    }
    has_params
}

/// 是否含 VCL NAL（类型 1/5）。
pub fn has_vcl(data: &[u8]) -> bool {
    split_nals(data)
        .iter()
        .any(|n| n.nal_type == 1 || n.nal_type == 5)
}

/// 是否为关键帧（含 IDR NAL）。
pub fn is_keyframe(data: &[u8]) -> bool {
    split_nals(data).iter().any(|n| n.nal_type == 5)
}

/// 提取 Annex-B 数据里的参数集（SPS/PPS），拼成一段 Annex-B；没有则返回 None。
pub fn extract_parameter_sets(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    for nal in split_nals(data) {
        if nal.nal_type == 7 || nal.nal_type == 8 {
            out.extend_from_slice(nal.bytes);
        }
    }
    (!out.is_empty()).then_some(out)
}

/// 从 Annex-B 数据里找 SPS 并解析宽高。
pub fn find_sps(data: &[u8]) -> Option<SpsInfo> {
    for nal in split_nals(data) {
        if nal.nal_type == 7 {
            if let Some(info) = parse_sps(nal.bytes) {
                return Some(info);
            }
        }
    }
    None
}

/// 去掉起始码，返回 NAL 负载（从 nal header 字节开始）。
fn nal_payload(bytes: &[u8]) -> &[u8] {
    if bytes.len() >= 4 && bytes[0] == 0 && bytes[1] == 0 && bytes[2] == 0 && bytes[3] == 1 {
        &bytes[4..]
    } else if bytes.len() >= 3 && bytes[0] == 0 && bytes[1] == 0 && bytes[2] == 1 {
        &bytes[3..]
    } else {
        bytes
    }
}

/// 去掉防竞争字节 00 00 03。
fn remove_emulation_prevention(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut zeros = 0usize;
    for &b in data {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        out.push(b);
        if b == 0 {
            zeros += 1;
        } else {
            zeros = 0;
        }
    }
    out
}

struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn read_bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.bit_pos / 8)?;
        let shift = 7 - (self.bit_pos % 8);
        self.bit_pos += 1;
        Some(u32::from((byte >> shift) & 1))
    }

    fn read_bits(&mut self, count: u32) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..count {
            value = (value << 1) | self.read_bit()?;
        }
        Some(value)
    }

    /// 无符号指数哥伦布。
    fn read_ue(&mut self) -> Option<u32> {
        let mut leading_zeros = 0u32;
        while self.read_bit()? == 0 {
            leading_zeros += 1;
            if leading_zeros > 31 {
                return None;
            }
        }
        let mut suffix = 0u32;
        for _ in 0..leading_zeros {
            suffix = (suffix << 1) | self.read_bit()?;
        }
        Some(((1u32 << leading_zeros) - 1) + suffix)
    }

    /// 有符号指数哥伦布。
    fn read_se(&mut self) -> Option<i32> {
        let code = self.read_ue()?;
        let magnitude = (code / 2) as i32;
        if code % 2 == 0 {
            Some(-magnitude)
        } else {
            Some(magnitude + 1)
        }
    }
}

fn skip_scaling_list(br: &mut BitReader<'_>, size: usize) -> Option<()> {
    let mut last_scale = 8i32;
    let mut next_scale = 8i32;
    for _ in 0..size {
        if next_scale != 0 {
            let delta = br.read_se()?;
            next_scale = (last_scale + delta + 256) % 256;
        }
        if next_scale != 0 {
            last_scale = next_scale;
        }
    }
    Some(())
}

/// 解析 SPS NAL（bytes 需含 Annex-B 起始码）。
pub fn parse_sps(bytes: &[u8]) -> Option<SpsInfo> {
    let payload = nal_payload(bytes);
    if payload.len() < 4 {
        return None;
    }
    let rbsp = remove_emulation_prevention(&payload[1..]); // 跳过 nal header
    let mut br = BitReader::new(&rbsp);
    let profile_idc = br.read_bits(8)? as u8;
    let _constraint_flags = br.read_bits(8)?;
    let level_idc = br.read_bits(8)? as u8;
    let _sps_id = br.read_ue()?;

    let mut chroma_format_idc = 1u32;
    let mut separate_colour_plane = false;
    let high_profile = matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    );
    if high_profile {
        chroma_format_idc = br.read_ue()?;
        if chroma_format_idc == 3 {
            separate_colour_plane = br.read_bit()? == 1;
        }
        let _bit_depth_luma_minus8 = br.read_ue()?;
        let _bit_depth_chroma_minus8 = br.read_ue()?;
        let _qpprime_y_zero_transform_bypass = br.read_bit()?;
        let seq_scaling_matrix_present = br.read_bit()? == 1;
        if seq_scaling_matrix_present {
            let lists = if chroma_format_idc != 3 { 8 } else { 12 };
            for i in 0..lists {
                let present = br.read_bit()? == 1;
                if present {
                    skip_scaling_list(&mut br, if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }

    let _log2_max_frame_num_minus4 = br.read_ue()?;
    let pic_order_cnt_type = br.read_ue()?;
    if pic_order_cnt_type == 0 {
        let _log2_max_pic_order_cnt_lsb_minus4 = br.read_ue()?;
    } else if pic_order_cnt_type == 1 {
        let _delta_pic_order_always_zero_flag = br.read_bit()?;
        let _offset_for_non_ref_pic = br.read_se()?;
        let _offset_for_top_to_bottom_field = br.read_se()?;
        let num_ref_frames_in_pic_order_cnt_cycle = br.read_ue()?;
        if num_ref_frames_in_pic_order_cnt_cycle > 255 {
            return None;
        }
        for _ in 0..num_ref_frames_in_pic_order_cnt_cycle {
            let _offset = br.read_se()?;
        }
    }
    let _max_num_ref_frames = br.read_ue()?;
    let _gaps_in_frame_num_value_allowed_flag = br.read_bit()?;
    let pic_width_in_mbs_minus1 = br.read_ue()?;
    let pic_height_in_map_units_minus1 = br.read_ue()?;
    let frame_mbs_only_flag = br.read_bit()?;
    if frame_mbs_only_flag == 0 {
        let _mb_adaptive_frame_field_flag = br.read_bit()?;
    }
    let _direct_8x8_inference_flag = br.read_bit()?;
    let frame_cropping_flag = br.read_bit()?;
    let (mut crop_left, mut crop_right, mut crop_top, mut crop_bottom) = (0u32, 0u32, 0u32, 0u32);
    if frame_cropping_flag == 1 {
        crop_left = br.read_ue()?;
        crop_right = br.read_ue()?;
        crop_top = br.read_ue()?;
        crop_bottom = br.read_ue()?;
    }

    let width_mbs = pic_width_in_mbs_minus1.checked_add(1)?;
    let height_map_units = pic_height_in_map_units_minus1.checked_add(1)?;
    let frame_height_mbs = (2 - frame_mbs_only_flag).checked_mul(height_map_units)?;
    let mut width = width_mbs.checked_mul(16)?;
    let mut height = frame_height_mbs.checked_mul(16)?;

    // 裁剪单位：4:2:0 → (2,2)，4:2:2 → (2,1)，4:4:4/monochrome → (1,1)
    let (sub_width_c, sub_height_c) = match chroma_format_idc {
        1 => (2u32, 2u32),
        2 => (2, 1),
        3 => (1, 1),
        _ => (1, 1),
    };
    let (crop_unit_x, crop_unit_y) = if chroma_format_idc == 0 || separate_colour_plane {
        (1u32, 2 - frame_mbs_only_flag)
    } else {
        (sub_width_c, sub_height_c * (2 - frame_mbs_only_flag))
    };
    width = width.checked_sub((crop_left + crop_right).checked_mul(crop_unit_x)?)?;
    height = height.checked_sub((crop_top + crop_bottom).checked_mul(crop_unit_y)?)?;
    if width == 0 || height == 0 {
        return None;
    }
    Some(SpsInfo {
        width,
        height,
        profile_idc,
        level_idc,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 来自 hnscrcpy 的 golden 样本（MRT-AL10 / uitest 6.0.2.3，屏幕 1272x2860）：
    /// SPS(7)+PPS(8) 共 33 字节，解码后应为 1272x2860。
    fn golden_sps_pps() -> Vec<u8> {
        vec![
            0, 0, 0, 1, 0x67, 0x64, 0x00, 0x34, 0xac, 0xb7, 0x02, 0x80, 0x0b, 0x3b, 0x2d, 0xcd,
            0x40, 0x43, 0x41, 0x41, 0xe1, 0x00, 0x85, 0xc0,
            0, 0, 0, 1, 0x68, 0xee, 0x33, 0xc8, 0xf0,
        ]
    }

    #[test]
    fn parses_sps_dimensions_from_golden_sample() {
        let info = find_sps(&golden_sps_pps()).expect("SPS 应可解析");
        assert_eq!((info.width, info.height), (1272, 2860));
        assert_eq!(info.profile_idc, 100);
        assert_eq!(info.level_idc, 52);
    }

    #[test]
    fn classifies_parameter_sets_and_keyframes() {
        let params = golden_sps_pps();
        assert!(is_parameter_sets(&params));
        assert!(!has_vcl(&params));
        assert!(!is_keyframe(&params));

        let mut idr = params.clone();
        idr.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84]);
        assert!(has_vcl(&idr));
        assert!(is_keyframe(&idr));
        assert!(!is_parameter_sets(&idr));

        let p_frame = vec![0u8, 0, 0, 1, 0x41, 0x9a, 0x00];
        assert!(has_vcl(&p_frame));
        assert!(!is_keyframe(&p_frame));
    }

    #[test]
    fn split_nals_handles_three_and_four_byte_start_codes() {
        let data = [
            0u8, 0, 0, 1, 0x67, 0xAA, 0, 0, 0, 1, 0x68, 0xBB, 0, 0, 1, 0x65, 0xCC, 0xDD,
        ];
        let nals = split_nals(&data);
        assert_eq!(nals.len(), 3);
        assert_eq!(nals[0].nal_type, 7);
        assert_eq!(nals[1].nal_type, 8);
        assert_eq!(nals[2].nal_type, 5);
        assert!(nals[2].bytes.ends_with(&[0xCC, 0xDD]));
    }

    #[test]
    fn extracts_parameter_sets_from_mixed_access_unit() {
        let mut data = golden_sps_pps();
        data.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84]);
        let params = extract_parameter_sets(&data).expect("应提取出参数集");
        assert!(is_parameter_sets(&params));
        assert_eq!(params.len(), 33);
        assert!(find_sps(&params).is_some());
        assert!(extract_parameter_sets(&[0, 0, 0, 1, 0x65, 0x88]).is_none());
    }

    #[test]
    fn malformed_input_is_safe() {
        assert!(find_sps(&[]).is_none());
        assert!(find_sps(&[0, 0, 0, 1, 0x67]).is_none());
        assert!(parse_sps(&[0, 0, 1, 0x67, 0x64]).is_none());
        assert!(split_nals(&[]).is_empty());
        assert!(!is_parameter_sets(&[]));
    }
}