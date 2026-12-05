//! 能力协商的纯逻辑：legacy 默认值、双方交集、按能力位决策。
//!
//! 规范见 spec/CAPABILITIES.md。本模块只做纯函数，不碰网络/线程，方便三端
//! 用同一套语义：Rust 侧直接引用，Kotlin/ArkTS 侧照抄同样的规则（conformance
//! 向量 spec/vectors/caps-*.json 锁住线格式，本模块锁住语义）。
//!
//! 关键规则（CAPABILITIES.md §3–§4）：
//! - 双方能力取交集，任一方未声明即视为不支持；
//! - 老端不发 CAPS：按 legacy_peer_caps() 的默认值处理；
//! - 未知 feature bit 保留，不能因为不认识就断开或改变语义；
//! - VIEW_ONLY 只有被控端有意义，客户端不得用它表达「我不想控制」。

use crate::message::Caps;
use crate::{audio_bits, codec_bits, feature_bits};

/// 老端（不发 0x08/0x09）的默认能力。两个方向共用：
/// 老客户端 → 新被控端、新客户端 → 老被控端，都按这张表（CAPABILITIES.md §4）。
///
/// - 块模式：LOSSLESS + JPEG + RAW
/// - 多显示器 / 键盘 / IME：沿用旧行为
/// - 窗口 / 视频 / 音频 / FrameRate 提示：不支持
pub const fn legacy_peer_caps() -> Caps {
    Caps {
        features: feature_bits::MULTI_DISPLAY | feature_bits::KEYBOARD | feature_bits::IME,
        max_fps: 0,
        max_block_size: 0,
        codec_mask: codec_bits::BLOCKS,
        audio_mask: 0,
    }
}

/// 协商结果：双方能力的交集 + 双方上限的保守取值。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NegotiatedCaps {
    /// 双方都声明支持的能力位（交集）。
    pub features: u32,
    /// 双方都接受的最大帧率（取非零较小值；0 = 双方都没声明）。
    pub max_fps: u16,
    /// 双方都接受的最大块边长（取非零较小值；0 = 双方都没声明）。
    pub max_block_size: u16,
    /// 双方都支持的编码方式（交集）。
    pub codec_mask: u8,
    /// 双方都支持的音频编码（交集）。
    pub audio_mask: u8,
}

impl NegotiatedCaps {
    /// 求交集。未知 feature bit 也会保留在交集里——本端不认识不代表要清掉，
    /// 语义由认识的一方自行处理。
    ///
    /// VIEW_ONLY 是例外：它只有被控端有意义（CAPABILITIES.md §2），客户端不需要、
    /// 也不应该声明它；所以按 OR 保留——只要被控端声明了，协商结果就带 VIEW_ONLY。
    pub fn intersect(local: Caps, peer: Caps) -> Self {
        let view_only = (local.features | peer.features) & feature_bits::VIEW_ONLY;
        Self {
            features: (local.features & peer.features) | view_only,
            max_fps: min_declared(local.max_fps, peer.max_fps),
            max_block_size: min_declared(local.max_block_size, peer.max_block_size),
            codec_mask: local.codec_mask & peer.codec_mask,
            audio_mask: local.audio_mask & peer.audio_mask,
        }
    }

    /// 单方视角的「能力视图」：只裁剪本端能力，不引入对端未知位。
    pub fn local_only(local: Caps) -> Self {
        Self {
            features: local.features,
            max_fps: local.max_fps,
            max_block_size: local.max_block_size,
            codec_mask: local.codec_mask,
            audio_mask: local.audio_mask,
        }
    }

    pub fn supports(&self, feature: u32) -> bool {
        self.features & feature != 0
    }

    pub fn supports_codec(&self, codec_bit: u8) -> bool {
        self.codec_mask & codec_bit != 0
    }

    pub fn supports_audio(&self, audio_bit: u8) -> bool {
        self.audio_mask & audio_bit != 0
    }

    /// 窗口模式（C1–C7 + 0x33–0x36）。
    pub fn window_mode(&self) -> bool {
        self.supports(feature_bits::WINDOW_MODE)
    }

    /// 被控端只投屏/协助：客户端必须隐藏键鼠入口、不发输入。
    pub fn view_only(&self) -> bool {
        self.supports(feature_bits::VIEW_ONLY)
    }

    /// 视频通道选用的编码位（CAPABILITIES.md §5：先 H.264，HEVC 后置）。
    ///
    /// 必须同时满足两层声明才算支持：feature 位（VIDEO_H264/VIDEO_HEVC）是总开关，
    /// codec_mask 是逐编码的细节位；两者不一致时按不支持处理（保守）。
    /// 返回 codec_bits 中的一位；都不支持时返回 0。
    pub fn preferred_video_codec(&self) -> u8 {
        if self.supports(feature_bits::VIDEO_H264) && self.supports_codec(codec_bits::H264) {
            codec_bits::H264
        } else if self.supports(feature_bits::VIDEO_HEVC) && self.supports_codec(codec_bits::HEVC) {
            codec_bits::HEVC
        } else {
            0
        }
    }

    /// 是否可用块模式编码（LOSSLESS/JPEG/RAW 任一）。
    pub fn block_mode(&self) -> bool {
        self.codec_mask & codec_bits::BLOCKS != 0
    }

    /// Opus 音频是否可用：feature 位 AUDIO_OPUS 与 audio_mask 必须同时声明。
    pub fn audio_opus(&self) -> bool {
        self.supports(feature_bits::AUDIO_OPUS) && self.supports_audio(audio_bits::OPUS)
    }
}

/// 双方上限取「保守」值：未声明（0）时用另一方；都非零取小；都 0 保持 0。
fn min_declared(a: u16, b: u16) -> u16 {
    match (a, b) {
        (0, x) | (x, 0) => x,
        (x, y) => x.min(y),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(features: u32) -> Caps {
        Caps {
            features,
            max_fps: 0,
            max_block_size: 0,
            codec_mask: codec_bits::BLOCKS,
            audio_mask: 0,
        }
    }

    fn host_local() -> Caps {
        Caps {
            features: u32::MAX,
            max_fps: 30,
            max_block_size: 64,
            codec_mask: 0xff,
            audio_mask: 0xff,
        }
    }

    #[test]
    fn legacy_defaults_match_spec_table() {
        let legacy = legacy_peer_caps();
        assert!(!legacy.supports(feature_bits::WINDOW_MODE));
        assert!(!legacy.supports(feature_bits::VIDEO_H264));
        assert!(!legacy.supports(feature_bits::AUDIO_OPUS));
        assert!(legacy.supports(feature_bits::MULTI_DISPLAY));
        assert!(legacy.supports(feature_bits::KEYBOARD));
        assert!(legacy.supports(feature_bits::IME));
        assert!(!legacy.supports(feature_bits::FRAME_RATE_HINT));
        assert_eq!(legacy.codec_mask, codec_bits::BLOCKS);
        assert_eq!(legacy.audio_mask, 0);
    }

    #[test]
    fn intersect_is_commutative_and_conservative() {
        let host = Caps {
            features: feature_bits::WINDOW_MODE
                | feature_bits::MULTI_DISPLAY
                | feature_bits::AUDIO_OPUS
                | feature_bits::VIDEO_H264,
            max_fps: 60,
            max_block_size: 64,
            codec_mask: codec_bits::LOSSLESS | codec_bits::JPEG | codec_bits::H264,
            audio_mask: audio_bits::OPUS,
        };
        let client = Caps {
            features: feature_bits::WINDOW_MODE
                | feature_bits::FRAME_RATE_HINT
                | feature_bits::VIDEO_H264,
            max_fps: 120,
            max_block_size: 128,
            codec_mask: codec_bits::JPEG | codec_bits::RAW | codec_bits::H264 | codec_bits::HEVC,
            audio_mask: audio_bits::OPUS,
        };
        let ab = NegotiatedCaps::intersect(host, client);
        let ba = NegotiatedCaps::intersect(client, host);
        assert_eq!(ab, ba);
        assert!(ab.window_mode());
        assert!(
            !ab.supports(feature_bits::FRAME_RATE_HINT),
            "只有客户端声明"
        );
        assert!(!ab.audio_opus(), "只有被控端声明 → 交集为空");
        assert_eq!(ab.max_fps, 60);
        assert_eq!(ab.max_block_size, 64);
        assert_eq!(ab.codec_mask, codec_bits::JPEG | codec_bits::H264);
        assert_eq!(ab.preferred_video_codec(), codec_bits::H264);
        assert!(!ab.view_only());
    }

    #[test]
    fn legacy_client_to_new_host_has_no_window_video_audio() {
        let host = NegotiatedCaps::local_only(host_local());
        let n = NegotiatedCaps::intersect(host_local(), legacy_peer_caps());
        assert!(!n.window_mode());
        assert_eq!(n.preferred_video_codec(), 0);
        assert!(!n.audio_opus());
        assert!(n.block_mode());
        assert_eq!(n.codec_mask, codec_bits::BLOCKS);
        assert_eq!(n.max_fps, 30, "legacy 未声明帧率 → 用本端上限");
        assert!(host.window_mode(), "本端能力不受对端影响");
    }

    #[test]
    fn unknown_feature_bits_survive_intersection() {
        let unknown = 1u32 << 31;
        let a = caps(unknown | feature_bits::WINDOW_MODE);
        let b = caps(unknown | feature_bits::WINDOW_MODE);
        let n = NegotiatedCaps::intersect(a, b);
        assert!(n.supports(unknown));
        assert!(n.window_mode());
        assert!(!n.supports(feature_bits::AUDIO_OPUS));
    }

    #[test]
    fn empty_codec_intersection_falls_back_to_no_video() {
        let host = Caps {
            codec_mask: codec_bits::H264,
            ..caps(feature_bits::VIDEO_H264)
        };
        let client = Caps {
            codec_mask: codec_bits::LOSSLESS,
            ..caps(feature_bits::VIDEO_H264)
        };
        let n = NegotiatedCaps::intersect(host, client);
        assert_eq!(n.codec_mask, 0);
        assert_eq!(n.preferred_video_codec(), 0);
        assert!(!n.block_mode());
    }

    #[test]
    fn view_only_is_reported() {
        let n =
            NegotiatedCaps::intersect(caps(feature_bits::VIEW_ONLY), caps(feature_bits::VIEW_ONLY));
        assert!(n.view_only());
    }
}
